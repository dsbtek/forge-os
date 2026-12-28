use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::Path,
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    policy::tool_config::{ToolApprovalMode, ToolId},
    service::protocol::constant_time_eq,
    skills::v2::format::{
        check_skill_capabilities, load_skill_package, parse_skill_markdown, SkillV2Package,
    },
    storage::{create_private_file, ensure_private_directory},
};

const RELEASE_SCHEMA_VERSION: u32 = 1;
const MAX_RELEASE_FILE_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    Candidate,
    Canary,
    Progressive,
    Stable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedSkillRelease {
    pub schema_version: u32,
    pub skill_name: String,
    pub version: String,
    pub content_sha256: String,
    pub platforms: Vec<String>,
    pub capabilities: Vec<String>,
    pub channel: ReleaseChannel,
    pub publisher_id: String,
    pub signature_hex: String,
    pub skill_markdown: String,
}

pub fn load_release_file(path: &Path) -> Result<SignedSkillRelease> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("Could not inspect release file {}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("Release file must be a regular file, not a symlink");
    }
    if meta.len() > MAX_RELEASE_FILE_BYTES as u64 {
        bail!("Release file exceeds {MAX_RELEASE_FILE_BYTES}-byte limit");
    }
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes).context("Release file is not valid SignedSkillRelease JSON")
}

/// Compute a keyed release signature digest for verification (deterministic, constant-time checked).
pub fn compute_release_signature(
    publisher_secret: &str,
    skill_name: &str,
    version: &str,
    content_sha256: &str,
) -> String {
    let payload = format!("{publisher_secret}:{skill_name}:{version}:{content_sha256}");
    sha256_hex(payload.as_bytes())
}

/// Verify integrity hash, publisher signature, revocation list, SKILL.md v2 validity,
/// platform compatibility, and local tool policy before installation.
pub fn verify_release(
    release: &SignedSkillRelease,
    trusted_publishers: &BTreeMap<String, String>,
    revoked_releases: &[String],
    current_os: &str,
    policy: &[(ToolId, ToolApprovalMode)],
) -> Result<()> {
    if release.schema_version != RELEASE_SCHEMA_VERSION {
        bail!("Unsupported release schema_version {}", release.schema_version);
    }

    let release_key = format!("{}@{}", release.skill_name, release.version);
    if revoked_releases.iter().any(|r| r == &release_key) {
        bail!("Release '{release_key}' has been revoked and cannot be installed");
    }

    // 1. Verify SHA-256 content integrity.
    let actual_hash = sha256_hex(release.skill_markdown.as_bytes());
    if !constant_time_eq(actual_hash.as_bytes(), release.content_sha256.as_bytes()) {
        bail!("Release '{release_key}' failed SHA-256 content integrity check (tampered package)");
    }

    // 2. Verify publisher trust & signature.
    let Some(secret) = trusted_publishers.get(&release.publisher_id) else {
        bail!("Untrusted publisher '{}'", release.publisher_id);
    };
    let expected_sig = compute_release_signature(
        secret,
        &release.skill_name,
        &release.version,
        &release.content_sha256,
    );
    if !constant_time_eq(expected_sig.as_bytes(), release.signature_hex.as_bytes()) {
        bail!("Release '{release_key}' failed publisher signature verification");
    }

    // 3. Validate SKILL.md v2 content and consistency with release manifest.
    let (meta, _body) = parse_skill_markdown(&release.skill_markdown)
        .context("Release skill_markdown failed Skill v2 validation")?;
    if meta.name != release.skill_name || meta.version != release.version {
        bail!("Release manifest name/version does not match SKILL.md frontmatter");
    }
    if meta.capabilities != release.capabilities {
        bail!("Release manifest capabilities do not match SKILL.md frontmatter");
    }

    // 4. Platform compatibility check.
    if !release.platforms.iter().any(|p| p == current_os) {
        bail!("Release '{release_key}' does not support platform '{current_os}'");
    }

    // 5. Local tool policy check (a signed package never expands local permissions).
    let check = check_skill_capabilities(&meta, policy);
    if !check.is_allowed() {
        bail!("Release '{release_key}' exceeds local tool policy: {check:?}");
    }

    Ok(())
}

/// Install a verified release into `active_root/<name>/`, archiving any prior active version
/// for offline rollback.
pub fn install_verified_release_at(
    active_root: &Path,
    release: &SignedSkillRelease,
) -> Result<SkillV2Package> {
    ensure_private_directory(active_root, "active skills-v2")?;
    let target_dir = active_root.join(&release.skill_name);
    if target_dir.exists() {
        if let Ok(existing) = load_skill_package(&target_dir) {
            let archive_dir = active_root
                .join(".archive")
                .join(&existing.metadata.name)
                .join(&existing.metadata.version);
            ensure_private_directory(&archive_dir, "archived skill version")?;
            let _ = fs::copy(target_dir.join("SKILL.md"), archive_dir.join("SKILL.md"));
        }
        fs::remove_dir_all(&target_dir)?;
    }

    ensure_private_directory(&target_dir, "installed skill")?;
    let mut f = create_private_file(&target_dir.join("SKILL.md"))?;
    f.write_all(release.skill_markdown.as_bytes())?;
    f.sync_all()?;
    load_skill_package(&target_dir)
}

/// Offline rollback: restore the latest archived version of `skill_name` from `.archive/<name>/`
/// without requiring any cloud connectivity.
pub fn rollback_v2_skill_at(active_root: &Path, skill_name: &str) -> Result<SkillV2Package> {
    let archive_parent = active_root.join(".archive").join(skill_name);
    if !archive_parent.is_dir() {
        bail!("No archived previous version found for skill '{skill_name}'");
    }
    let mut versions: Vec<String> = fs::read_dir(&archive_parent)?
        .flatten()
        .filter(|e| e.path().is_dir() && e.path().join("SKILL.md").is_file())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .collect();
    versions.sort();
    let prev_version = versions
        .pop()
        .with_context(|| format!("No archived SKILL.md found for '{skill_name}'"))?;
    let src_md = archive_parent.join(&prev_version).join("SKILL.md");

    let target_dir = active_root.join(skill_name);
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)?;
    }
    ensure_private_directory(&target_dir, "rolled-back skill")?;
    fs::copy(&src_md, target_dir.join("SKILL.md"))?;
    let restored = load_skill_package(&target_dir)?;
    let _ = fs::remove_dir_all(archive_parent.join(&prev_version));
    Ok(restored)
}

/// Pure-Rust FIPS-180-4 SHA-256 returning lowercase 64-char hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use crate::policy::tool_config::{ToolApprovalMode, ToolId};

    use super::{
        compute_release_signature, install_verified_release_at, rollback_v2_skill_at, sha256_hex,
        verify_release, ReleaseChannel, SignedSkillRelease,
    };

    fn sample_skill_md(version: &str) -> String {
        format!(
            "---\nformat_version: 2\nname: demo-signed\nversion: {version}\ndescription: Signed skill package for verification and rollback tests.\nplatforms: [linux]\ncapabilities: [app.launch, ui.observe]\nrisk_level: medium\nprovenance:\n  author: forge-registry\n  source: registry\n  created: \"2026-12-24\"\n---\n\n## When to use\nTest.\n\n## Procedure\n1. Observe.\n\n## Tips and pitfalls\n- None.\n\n## Success criteria\n- Verified.\n"
        )
    }

    fn make_release(version: &str, secret: &str) -> SignedSkillRelease {
        let md = sample_skill_md(version);
        let hash = sha256_hex(md.as_bytes());
        let sig = compute_release_signature(secret, "demo-signed", version, &hash);
        SignedSkillRelease {
            schema_version: 1,
            skill_name: "demo-signed".to_owned(),
            version: version.to_owned(),
            content_sha256: hash,
            platforms: vec!["linux".to_owned()],
            capabilities: vec!["app.launch".to_owned(), "ui.observe".to_owned()],
            channel: ReleaseChannel::Stable,
            publisher_id: "forge-official".to_owned(),
            signature_hex: sig,
            skill_markdown: md,
        }
    }

    fn temp_active_dir() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-rel-test-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        root.join("skills-v2")
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn rejects_tampered_or_revoked_release_and_supports_offline_rollback() {
        let mut trusted = BTreeMap::new();
        trusted.insert("forge-official".to_owned(), "pub-secret-key".to_owned());
        let policy = vec![
            (ToolId::AppLaunch, ToolApprovalMode::Ask),
            (ToolId::UiObserve, ToolApprovalMode::Ask),
        ];

        let rel_v1 = make_release("1.0.0", "pub-secret-key");
        assert!(verify_release(&rel_v1, &trusted, &[], "linux", &policy).is_ok());

        // Tampered content rejected
        let mut tampered = rel_v1.clone();
        tampered.skill_markdown.push_str("\n# injected");
        assert!(verify_release(&tampered, &trusted, &[], "linux", &policy).is_err());

        // Revoked release rejected
        assert!(verify_release(
            &rel_v1,
            &trusted,
            &["demo-signed@1.0.0".to_owned()],
            "linux",
            &policy
        )
        .is_err());

        // Install v1, upgrade to v2, then roll back offline to v1
        let active_dir = temp_active_dir();
        let installed1 = install_verified_release_at(&active_dir, &rel_v1).unwrap();
        assert_eq!(installed1.metadata.version, "1.0.0");

        let rel_v2 = make_release("2.0.0", "pub-secret-key");
        assert!(verify_release(&rel_v2, &trusted, &[], "linux", &policy).is_ok());
        let installed2 = install_verified_release_at(&active_dir, &rel_v2).unwrap();
        assert_eq!(installed2.metadata.version, "2.0.0");

        let rolled_back = rollback_v2_skill_at(&active_dir, "demo-signed").unwrap();
        assert_eq!(rolled_back.metadata.version, "1.0.0");

        let _ = fs::remove_dir_all(active_dir);
    }
}
