use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use serde::Serialize;

use crate::model::ModelClient;

use super::{manifest::SkillManifest, registry::ActiveSkillDocument};

const EMBEDDING_MODEL: &str = "all-minilm-l6-v2";
const MIN_RELEVANCE_SCORE: f32 = 0.15;
const SEMANTIC_WEIGHT: f32 = 0.65;
const KEYWORD_WEIGHT: f32 = 0.35;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalMethod {
    Hybrid,
    KeywordFallback,
}

#[derive(Clone, Debug)]
pub struct RetrievedSkill {
    pub manifest: SkillManifest,
    pub path: PathBuf,
    pub score: f32,
    pub method: RetrievalMethod,
}

#[derive(Debug, Serialize)]
pub struct RetrievedSkillSummary<'a> {
    pub id: &'a str,
    pub version: &'a str,
    pub name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<&'a str>,
    pub score: f32,
    pub method: RetrievalMethod,
    pub capabilities: Vec<&'static str>,
}

impl RetrievedSkill {
    pub fn summary(&self) -> RetrievedSkillSummary<'_> {
        RetrievedSkillSummary {
            id: &self.manifest.id,
            version: &self.manifest.version,
            name: &self.manifest.name,
            domain: self.manifest.domain.as_deref(),
            score: (self.score * 1000.0).round() / 1000.0,
            method: self.method,
            capabilities: self
                .manifest
                .capabilities
                .iter()
                .map(|cap| cap.as_str())
                .collect(),
        }
    }
}

/// Retrieve the top-k most relevant active skills for `task`.
/// Uses `all-minilm-l6-v2` embeddings combined with BM25/keyword scoring when `model` is
/// available, and falls back deterministically to BM25/keyword scoring when offline.
pub async fn retrieve_skills(
    task: &str,
    docs: &[ActiveSkillDocument],
    model: Option<&ModelClient>,
    top_k: usize,
) -> Vec<RetrievedSkill> {
    if docs.is_empty() || task.trim().is_empty() || top_k == 0 {
        return Vec::new();
    }

    let doc_texts: Vec<String> = docs
        .iter()
        .map(|doc| skill_search_text(&doc.manifest))
        .collect();
    let kw_scores = keyword_bm25_scores(task, docs, &doc_texts);

    let semantic_scores = match model {
        Some(client) => fetch_semantic_scores(client, task, &doc_texts).await,
        None => None,
    };

    let (method, combined_scores): (RetrievalMethod, Vec<f32>) = match semantic_scores {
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

    let mut ranked: Vec<RetrievedSkill> = docs
        .iter()
        .zip(combined_scores)
        .filter(|(_, score)| *score >= MIN_RELEVANCE_SCORE)
        .map(|(doc, score)| RetrievedSkill {
            manifest: doc.manifest.clone(),
            path: doc.path.clone(),
            score,
            method,
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.manifest.id.cmp(&b.manifest.id))
    });
    ranked.truncate(top_k);
    ranked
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

fn skill_search_text(manifest: &SkillManifest) -> String {
    let mut parts = vec![manifest.name.clone(), manifest.description.clone()];
    if let Some(domain) = &manifest.domain {
        parts.push(domain.clone());
    }
    if !manifest.tags.is_empty() {
        parts.push(manifest.tags.join(" "));
    }
    if !manifest.applications.is_empty() {
        parts.push(manifest.applications.join(" "));
    }
    if let Some(guidance) = &manifest.guidance {
        let truncated: String = guidance.chars().take(500).collect();
        parts.push(truncated);
    }
    parts.join(" ")
}

fn keyword_bm25_scores(task: &str, docs: &[ActiveSkillDocument], doc_texts: &[String]) -> Vec<f32> {
    let query_tokens = tokenize(task);
    if query_tokens.is_empty() {
        return vec![0.0; docs.len()];
    }

    let doc_token_lists: Vec<Vec<String>> = doc_texts.iter().map(|t| tokenize(t)).collect();
    let avg_dl = (doc_token_lists.iter().map(|t| t.len()).sum::<usize>() as f32
        / docs.len().max(1) as f32)
        .max(1.0);

    let mut df: HashMap<&str, usize> = HashMap::new();
    for tokens in &doc_token_lists {
        let unique: HashSet<&str> = tokens.iter().map(String::as_str).collect();
        for token in unique {
            *df.entry(token).or_insert(0) += 1;
        }
    }

    let n = docs.len() as f32;
    let k1 = 1.2f32;
    let b = 0.75f32;

    let query_set: HashSet<&str> = query_tokens.iter().map(String::as_str).collect();
    let max_possible_idf: f32 = query_set
        .iter()
        .map(|qt| {
            let doc_freq = *df.get(qt).unwrap_or(&0) as f32;
            ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0)
                .ln()
                .max(0.1)
        })
        .sum::<f32>()
        .max(0.1);

    doc_token_lists
        .iter()
        .zip(docs.iter())
        .map(|(tokens, doc)| {
            if tokens.is_empty() {
                return 0.0;
            }
            let dl = tokens.len() as f32;
            let mut tf_map: HashMap<&str, usize> = HashMap::new();
            for token in tokens {
                *tf_map.entry(token.as_str()).or_insert(0) += 1;
            }

            let mut bm25 = 0.0f32;
            for qt in &query_set {
                let tf = *tf_map.get(qt).unwrap_or(&0) as f32;
                if tf > 0.0 {
                    let doc_freq = *df.get(qt).unwrap_or(&0) as f32;
                    let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0)
                        .ln()
                        .max(0.1);
                    let denom = tf + k1 * (1.0 - b + b * (dl / avg_dl));
                    bm25 += idf * ((tf * (k1 + 1.0)) / denom);
                }
            }

            // Normalize roughly to [0.0, 1.0] and add a small bonus for explicit tag/domain match.
            let mut normalized = (bm25 / (max_possible_idf * 1.5)).min(1.0);
            let tag_match = doc.manifest.tags.iter().any(|tag| {
                let tag_lower = tag.to_ascii_lowercase();
                query_set.contains(tag_lower.as_str())
            });
            if tag_match {
                normalized = (normalized + 0.15).min(1.0);
            }
            normalized
        })
        .collect()
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f32::EPSILON {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 2)
        .map(str::to_ascii_lowercase)
        .filter(|word| !is_stopword(word))
        .collect()
}

fn is_stopword(word: &str) -> bool {
    matches!(
        word,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "into"
            | "onto"
            | "can"
            | "you"
            | "please"
            | "want"
            | "need"
            | "help"
            | "make"
            | "use"
            | "using"
            | "about"
            | "task"
            | "how"
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::{cosine_similarity, retrieve_skills, RetrievalMethod};
    use crate::skills::{manifest::SkillManifest, registry::ActiveSkillDocument};

    fn make_skill(
        id: &str,
        name: &str,
        desc: &str,
        domain: &str,
        tags: &[&str],
    ) -> ActiveSkillDocument {
        let manifest: SkillManifest = serde_json::from_value(json!({
            "format_version": 1,
            "id": id,
            "version": "1.0.0",
            "name": name,
            "description": desc,
            "domain": domain,
            "tags": tags,
            "guidance": format!("Follow best practices for {domain}."),
            "platforms": ["linux"],
            "applications": ["web"],
            "preconditions": ["Ready"],
            "capabilities": ["web.search"],
            "steps": [{
                "id": "step-one",
                "operation": "web.search",
                "parameters": {},
                "max_retries": 0
            }],
            "verification": [{
                "id": "verify-one",
                "condition": "file_exists",
                "parameters": {}
            }],
            "limitations": ["Bounded test skill."]
        }))
        .unwrap();
        ActiveSkillDocument {
            manifest,
            path: PathBuf::from(format!("/tmp/{id}.json")),
        }
    }

    #[tokio::test]
    async fn keyword_fallback_retrieves_browsing_or_coding_skill_by_task() {
        let docs = vec![
            make_skill(
                "web.browse-internet",
                "Browse the internet",
                "Search and navigate web pages on the internet using Firefox or web search.",
                "web-browsing",
                &["internet", "browse", "search", "web"],
            ),
            make_skill(
                "coding.rust-refactor",
                "Rust coding and refactoring",
                "Read, write, and refactor Rust source code and unit tests in the workspace.",
                "coding",
                &["rust", "coding", "refactor", "tests"],
            ),
        ];

        let web_hits =
            retrieve_skills("Browse the internet for Rust async docs", &docs, None, 3).await;
        assert!(!web_hits.is_empty());
        assert_eq!(web_hits[0].manifest.id, "web.browse-internet");
        assert_eq!(web_hits[0].method, RetrievalMethod::KeywordFallback);

        let code_hits =
            retrieve_skills("Help me with a Rust coding refactor", &docs, None, 3).await;
        assert!(!code_hits.is_empty());
        assert_eq!(code_hits[0].manifest.id, "coding.rust-refactor");
        assert_eq!(code_hits[0].method, RetrievalMethod::KeywordFallback);

        let no_hits = retrieve_skills("Play a piano sonata", &docs, None, 3).await;
        assert!(no_hits.is_empty());
    }

    #[test]
    fn cosine_similarity_handles_orthogonal_identical_and_empty_vectors() {
        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert_eq!(cosine_similarity(&[], &[1.0]), 0.0);
    }
}
