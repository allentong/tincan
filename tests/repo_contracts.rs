use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_json(rel: &str) -> Value {
    let path = repo_root().join(rel);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()))
}

fn is_40_hex(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn github_workflows_pin_all_actions_to_full_commit_shas() {
    let workflows_dir = repo_root().join(".github/workflows");
    let mut workflow_count = 0;
    for entry in fs::read_dir(&workflows_dir).unwrap() {
        let path = entry.unwrap().path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "yml" && ext != "yaml" {
            continue;
        }
        workflow_count += 1;
        let text = fs::read_to_string(&path).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            let Some(rest) = trimmed
                .strip_prefix("uses:")
                .or_else(|| trimmed.strip_prefix("- uses:"))
            else {
                continue;
            };
            let spec = rest
                .split('#')
                .next()
                .unwrap()
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if spec.starts_with("./") || spec.starts_with("docker://") {
                continue;
            }
            let Some((_, rev)) = spec.split_once('@') else {
                panic!(
                    "{}:{}: action {spec:?} has no pinned revision",
                    path.display(),
                    idx + 1
                );
            };
            assert!(
                is_40_hex(rev),
                "{}:{}: action {spec:?} must be pinned to a full 40-char commit SHA (found {rev:?})",
                path.display(),
                idx + 1
            );
        }
    }
    assert!(
        workflow_count > 0,
        "expected workflow files under .github/workflows"
    );
}

#[test]
fn release_versions_are_in_sync() {
    let cargo_version = env!("CARGO_PKG_VERSION");
    let plugin = read_json(".claude-plugin/plugin.json");
    let marketplace = read_json(".claude-plugin/marketplace.json");
    let manifest = read_json(".release-please-manifest.json");
    let config = read_json("release-please-config.json");

    assert_eq!(
        plugin["version"].as_str(),
        Some(cargo_version),
        ".claude-plugin/plugin.json version drifted from Cargo.toml ({cargo_version})"
    );
    assert_eq!(
        marketplace["metadata"]["version"].as_str(),
        Some(cargo_version),
        ".claude-plugin/marketplace.json metadata.version drifted from Cargo.toml ({cargo_version})"
    );
    assert_eq!(
        manifest["."].as_str(),
        Some(cargo_version),
        ".release-please-manifest.json drifted from Cargo.toml ({cargo_version})"
    );

    let extra_files = config["packages"]["."]["extra-files"]
        .as_array()
        .expect("release-please-config.json extra-files array");
    for entry in extra_files {
        let rel = entry["path"].as_str().expect("extra-files path string");
        assert!(
            Path::new(&repo_root().join(rel)).is_file(),
            "release-please extra-file {rel:?} does not exist"
        );
    }
}

#[test]
fn install_scripts_match_release_workflow_assets() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    let install_sh = fs::read_to_string(repo_root().join("install.sh")).unwrap();
    let install_ps1 = fs::read_to_string(repo_root().join("install.ps1")).unwrap();

    let targets: BTreeSet<&str> = workflow
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- target:"))
        .map(str::trim)
        .collect();
    assert_eq!(
        targets.len(),
        6,
        "unexpected release target count: {targets:?}"
    );

    for target in &targets {
        let (arch, os) = target
            .split_once('-')
            .unwrap_or_else(|| panic!("malformed target triple {target:?}"));
        if os.contains("windows") {
            assert!(
                install_ps1.contains(arch) && install_ps1.contains(os),
                "install.ps1 missing Windows release target {target}"
            );
            assert!(
                install_ps1.contains(".zip"),
                "install.ps1 must download .zip archives matching release.yml"
            );
        } else {
            assert!(
                install_sh.contains(arch) && install_sh.contains(os),
                "install.sh missing Unix release target {target}"
            );
            assert!(
                install_sh.contains(".tar.gz"),
                "install.sh must download .tar.gz archives matching release.yml"
            );
        }
    }

    for (name, script) in [("install.sh", &install_sh), ("install.ps1", &install_ps1)] {
        assert!(
            script.contains("allentong/tincan"),
            "{name} missing repository slug"
        );
        assert!(
            script.contains(".github/workflows/release.yml"),
            "{name} missing release.yml attestation workflow signer"
        );
    }
}

#[test]
fn repo_json_files_parse_cleanly() {
    for rel in [
        ".claude-plugin/plugin.json",
        ".claude-plugin/marketplace.json",
        "hooks/hooks.json",
        "release-please-config.json",
        ".release-please-manifest.json",
        "tests/live/harnesses.json",
    ] {
        let _ = read_json(rel);
    }
}
