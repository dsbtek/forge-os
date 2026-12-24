use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::PathBuf,
};

use anyhow::Result;
use serde::Serialize;

use crate::{
    model::ModelClient,
    policy::tool_config::{ToolApprovalMode, ToolId},
    skills::retriever::RetrievalMethod,
    storage::data_home_directory,
};

use super::format::{
    check_skill_capabilities, load_skill_package, CapabilityCheckResult, SkillV2Metadata,
    SkillV2Package,
};

const EMBEDDING_MODEL: &str = "all-minilm-l6-v2";
const MIN_RELEVANCE_SCORE: f32 = 0.12;
const SEMANTIC_WEIGHT: f32 = 0.65;
const KEYWORD_WEIGHT: f32 = 0.35;

#[derive(Clone, Debug, Serialize)]
pub struct RetrievedSkillV2 {
    pub package: SkillV2Package,
    pub score: f32,
    pub method: RetrievalMethod,
    pub capability_check: CapabilityCheckResult,
}

#[derive(Debug, Serialize)]
pub struct RetrievedSkillV2Summary<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub description: &'a str,
    pub score: f32,
    pub method: RetrievalMethod,
    pub capability_check: &'a CapabilityCheckResult,
    pub references: &'a [String],
    pub recipes: &'a [String],
}

impl RetrievedSkillV2 {
    pub fn summary(&self) -> RetrievedSkillV2Summary<'_> {
        RetrievedSkillV2Summary {
            name: &self.package.metadata.name,
            version: &self.package.metadata.version,
            description: &self.package.metadata.description,
            score: (self.score * 1000.0).round() / 1000.0,
            method: self.method,
            capability_check: &self.capability_check,
            references: &self.package.available_references,
            recipes: &self.package.available_recipes,
        }
    }
}

/// Discover validated v2 skill packages (Level 1 metadata only) from `./skills/`
/// and `<data_home>/forgeos/skills-v2/`. User-installed skills override bundled ones of the same name.
pub fn discover_skill_packages() -> Result<Vec<SkillV2Package>> {
    let mut roots = Vec::new();
    let bundled = PathBuf::from("skills");
    if bundled.is_dir() {
        roots.push(bundled);
    }
    if let Ok(home) = data_home_directory() {
        let user_dir = home.join("forgeos").join("skills-v2");
        if user_dir.is_dir() {
            roots.push(user_dir);
        }
    }
    discover_skill_packages_in(&roots)
}

pub fn discover_skill_packages_in(roots: &[PathBuf]) -> Result<Vec<SkillV2Package>> {
    let mut by_name: BTreeMap<String, SkillV2Package> = BTreeMap::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let entries = match fs::read_dir(root) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || !path.join("SKILL.md").exists() {
                continue;
            }
            if let Ok(pkg) = load_skill_package(&path) {
                by_name.insert(pkg.metadata.name.clone(), pkg);
            }
        }
    }
    Ok(by_name.into_values().collect())
}

/// Hybrid retrieval over Level 1 metadata (`name`, `description`, `applications`, `capabilities`).
/// Evaluates each candidate against the user's `tool-policy.json` without loading full bodies.
pub async fn retrieve_skills_v2(
    task: &str,
    packages: &[SkillV2Package],
    model: Option<&ModelClient>,
    policy: &[(ToolId, ToolApprovalMode)],
    top_k: usize,
) -> Vec<RetrievedSkillV2> {
    if packages.is_empty() || task.trim().is_empty() || top_k == 0 {
        return Vec::new();
    }

    let doc_texts: Vec<String> = packages
        .iter()
        .map(|p| metadata_search_text(&p.metadata))
        .collect();
    let kw_scores = keyword_scores(task, &doc_texts);

    let semantic_scores = match model {
        Some(client) => fetch_semantic_scores(client, task, &doc_texts).await,
        None => None,
    };

    let (method, combined): (RetrievalMethod, Vec<f32>) = match semantic_scores {
        Some(sem) => {
            let scores = sem
                .into_iter()
                .zip(kw_scores.iter())
                .map(|(s, &k)| (SEMANTIC_WEIGHT * s.max(0.0) + KEYWORD_WEIGHT * k).clamp(0.0, 1.0))
                .collect();
            (RetrievalMethod::Hybrid, scores)
        }
        None => (RetrievalMethod::KeywordFallback, kw_scores),
    };

    let mut ranked: Vec<RetrievedSkillV2> = packages
        .iter()
        .zip(combined)
        .filter(|(_, score)| *score >= MIN_RELEVANCE_SCORE)
        .map(|(pkg, score)| {
            let capability_check = check_skill_capabilities(&pkg.metadata, policy);
            RetrievedSkillV2 {
                package: pkg.clone(),
                score,
                method,
                capability_check,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.package.metadata.name.cmp(&b.package.metadata.name))
    });
    ranked.truncate(top_k);
    ranked
}

fn metadata_search_text(meta: &SkillV2Metadata) -> String {
    let mut parts = vec![meta.name.replace('-', " "), meta.description.clone()];
    if !meta.applications.is_empty() {
        parts.push(meta.applications.join(" ").replace('-', " "));
    }
    if !meta.capabilities.is_empty() {
        parts.push(meta.capabilities.join(" ").replace('.', " "));
    }
    parts.join(" ")
}

async fn fetch_semantic_scores(
    client: &ModelClient,
    task: &str,
    doc_texts: &[String],
) -> Option<Vec<f32>> {
    let mut inputs = Vec::with_capacity(1 + doc_texts.len());
    inputs.push(task);
    for text in doc_texts {
        inputs.push(text.as_str());
    }
    let embeddings = client.embed_batch(EMBEDDING_MODEL, &inputs).await.ok()?;
    if embeddings.len() != inputs.len() {
        return None;
    }
    let query_vec = &embeddings[0];
    Some(
        embeddings[1..]
            .iter()
            .map(|doc_vec| cosine_similarity(query_vec, doc_vec))
            .collect(),
    )
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        dot / denom
    }
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2 && !is_stopword(t))
        .map(str::to_owned)
        .collect()
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "the" | "and" | "for" | "with" | "that" | "this" | "from" | "into" | "your" | "use" | "to"
            | "in" | "on" | "of" | "an" | "is" | "it" | "my" | "me"
    )
}

fn keyword_scores(query: &str, doc_texts: &[String]) -> Vec<f32> {
    let q_tokens: HashSet<String> = tokenize(query).into_iter().collect();
    if q_tokens.is_empty() {
        return vec![0.0; doc_texts.len()];
    }

    let doc_token_lists: Vec<Vec<String>> = doc_texts.iter().map(|t| tokenize(t)).collect();
    let n = doc_texts.len() as f32;
    let avg_dl = (doc_token_lists.iter().map(|d| d.len()).sum::<usize>() as f32 / n).max(1.0);

    let mut df: HashMap<String, usize> = HashMap::new();
    for tokens in &doc_token_lists {
        let unique: HashSet<&String> = tokens.iter().collect();
        for tok in unique {
            *df.entry(tok.clone()).or_insert(0) += 1;
        }
    }

    let k1 = 1.5f32;
    let b = 0.75f32;
    let raw: Vec<f32> = doc_token_lists
        .iter()
        .map(|tokens| {
            let dl = tokens.len() as f32;
            let mut tf_map: HashMap<&str, usize> = HashMap::new();
            for t in tokens {
                *tf_map.entry(t.as_str()).or_insert(0) += 1;
            }
            q_tokens
                .iter()
                .map(|qt| {
                    let tf = *tf_map.get(qt.as_str()).unwrap_or(&0) as f32;
                    if tf == 0.0 {
                        return 0.0;
                    }
                    let doc_freq = *df.get(qt).unwrap_or(&0) as f32;
                    let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                    idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avg_dl))
                })
                .sum::<f32>()
        })
        .collect();

    let max_raw = raw.iter().copied().fold(0.0f32, f32::max);
    if max_raw <= 0.0 {
        return vec![0.0; doc_texts.len()];
    }
    raw.into_iter().map(|s| (s / max_raw).clamp(0.0, 1.0)).collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::{
        agent::validator::RiskLevel,
        policy::tool_config::{ToolApprovalMode, ToolId},
        skills::v2::format::{CapabilityCheckResult, SkillProvenance, SkillV2Metadata, SkillV2Package},
    };

    use super::retrieve_skills_v2;

    fn pkg(name: &str, desc: &str, apps: &[&str], caps: &[&str]) -> SkillV2Package {
        SkillV2Package {
            root: PathBuf::from(format!("skills/{name}")),
            metadata: SkillV2Metadata {
                format_version: 2,
                name: name.to_owned(),
                version: "1.0.0".to_owned(),
                description: desc.to_owned(),
                platforms: vec!["linux".to_owned()],
                applications: apps.iter().map(|s| (*s).to_owned()).collect(),
                capabilities: caps.iter().map(|s| (*s).to_owned()).collect(),
                risk_level: RiskLevel::Medium,
                dependencies: vec![],
                tests: vec![],
                provenance: SkillProvenance {
                    author: "bundled".to_owned(),
                    source: "bundled".to_owned(),
                    created: "2026-12-24".to_owned(),
                },
            },
            available_references: vec![],
            available_recipes: vec![],
        }
    }

    #[tokio::test]
    async fn retrieves_relevant_skill_and_flags_policy_refusals() {
        let packages = vec![
            pkg(
                "firefox-basics",
                "Open web pages and navigate URLs in Firefox browser.",
                &["firefox"],
                &["app.launch", "browser.navigate"],
            ),
            pkg(
                "writer-basics",
                "Draft, edit, and save text documents in LibreOffice Writer.",
                &["libreoffice-writer"],
                &["app.launch", "ui.snapshot", "ui.type"],
            ),
        ];
        let policy = vec![
            (ToolId::AppLaunch, ToolApprovalMode::Ask),
            (ToolId::BrowserNavigate, ToolApprovalMode::Ask),
            (ToolId::UiObserve, ToolApprovalMode::Ask),
            (ToolId::UiTypeText, ToolApprovalMode::Disabled),
        ];

        let results = retrieve_skills_v2(
            "Open Firefox and navigate to the documentation page",
            &packages,
            None,
            &policy,
            3,
        )
        .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].package.metadata.name, "firefox-basics");
        assert_eq!(results[0].capability_check, CapabilityCheckResult::Allowed);

        let writer_results = retrieve_skills_v2(
            "Draft a document in LibreOffice Writer",
            &packages,
            None,
            &policy,
            3,
        )
        .await;
        assert_eq!(writer_results.len(), 1);
        assert_eq!(writer_results[0].package.metadata.name, "writer-basics");
        assert!(matches!(
            writer_results[0].capability_check,
            CapabilityCheckResult::Refused { .. }
        ));
    }
}
