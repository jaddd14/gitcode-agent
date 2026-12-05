//! Embed the source revision in release version output.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-env-changed=GITCODE_COMMIT");
    if let Ok(output) = Command::new("git")
        .args(["rev-parse", "--git-path", "HEAD"])
        .output()
    {
        if output.status.success() {
            println!(
                "cargo:rerun-if-changed={}",
                String::from_utf8_lossy(&output.stdout).trim()
            );
        }
    }
    if let Ok(output) = Command::new("git")
        .args(["rev-parse", "--git-path", "refs/heads"])
        .output()
    {
        if output.status.success() {
            println!(
                "cargo:rerun-if-changed={}",
                String::from_utf8_lossy(&output.stdout).trim()
            );
        }
    }
    println!("cargo:rerun-if-changed=.git/packed-refs");
    let commit = std::env::var("GITCODE_COMMIT")
        .ok()
        .or_else(|| {
            let output = Command::new("git")
                .args(["rev-parse", "--short=12", "HEAD"])
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        })
        .filter(|value| {
            !value.is_empty() && value.len() <= 40 && value.bytes().all(|c| c.is_ascii_hexdigit())
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=GITCODE_COMMIT={commit}");
    emit_news();
}

/// Publish the two most recent release highlights so the startup header never
/// advertises a stale release.
///
/// `docs/news.txt` holds short operator-facing lines (`version|text`, newest
/// first) in the interface language; the English changelog is the fallback.
fn emit_news() {
    println!("cargo:rerun-if-changed=CHANGELOG.md");
    println!("cargo:rerun-if-changed=docs/news.txt");
    let mut entries = news_file();
    if entries.len() < 2 {
        entries.extend(changelog_news());
    }
    entries.truncate(2);
    let fallback = ("0.0.0".to_owned(), "—".to_owned());
    for index in 0..2 {
        let (version, text) = entries
            .get(index)
            .cloned()
            .unwrap_or_else(|| fallback.clone());
        println!("cargo:rustc-env=GITCODE_NEWS{index}_VERSION={version}");
        println!("cargo:rustc-env=GITCODE_NEWS{index}_TEXT={text}");
    }
}

/// Read `version|text` lines from the curated news file.
fn news_file() -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string("docs/news.txt") else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let (version, text) = line.split_once('|')?;
            let version = version.trim();
            let text = text.trim();
            (!version.is_empty() && !text.is_empty()).then(|| (version.to_owned(), text.to_owned()))
        })
        .collect()
}

/// Derive highlights from the newest changelog sections.
fn changelog_news() -> Vec<(String, String)> {
    let text = std::fs::read_to_string("CHANGELOG.md").unwrap_or_default();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut current: Option<String> = None;
    let mut waiting = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## [") {
            if let Some(version) = rest.split(']').next() {
                let version = version.trim().to_owned();
                if !version.is_empty() && version.chars().next().is_some_and(|c| c.is_ascii_digit())
                {
                    current = Some(version);
                    waiting = true;
                    continue;
                }
            }
        }
        if let Some(text) = waiting
            .then(|| trimmed.strip_prefix("- "))
            .flatten()
            .filter(|value| !value.is_empty())
        {
            if let Some(version) = current.take() {
                entries.push((version, shorten(text)));
                waiting = false;
            }
        }
        if entries.len() == 2 {
            break;
        }
    }
    entries
}

/// Keep the first sentence (or a bounded prefix) of a changelog bullet.
fn shorten(text: &str) -> String {
    let cleaned = text.replace(['`', '*', '_'], "");
    let cleaned = cleaned.trim();
    let stop = cleaned.find(". ").map_or(cleaned.len(), |index| index + 1);
    let sentence = &cleaned[..stop];
    if sentence.chars().count() <= 160 {
        return sentence.to_owned();
    }
    let mut cut = 0;
    for (count, (index, _)) in sentence.char_indices().enumerate() {
        if count >= 157 {
            cut = index;
            break;
        }
    }
    format!("{}…", &sentence[..cut])
}
