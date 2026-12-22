use std::process::Command;

fn env_or_git(env_key: &str, git_args: &[&str]) -> Option<String> {
    if let Ok(val) = std::env::var(env_key) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let output = Command::new("git").args(git_args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8(output.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "HEAD" {
        return None;
    }
    Some(trimmed.to_string())
}

fn main() {
    println!("cargo:rerun-if-env-changed=MARQUEE_GIT_SHA");
    println!("cargo:rerun-if-env-changed=MARQUEE_GIT_BRANCH");
    println!("cargo:rerun-if-changed=../../.git/HEAD");

    if let Some(sha) = env_or_git("MARQUEE_GIT_SHA", &["rev-parse", "--short=12", "HEAD"]) {
        let short = sha.chars().take(12).collect::<String>();
        println!("cargo:rustc-env=MARQUEE_BUILD_GIT_SHA={short}");
    }
    if let Some(branch) = env_or_git("MARQUEE_GIT_BRANCH", &["rev-parse", "--abbrev-ref", "HEAD"]) {
        println!("cargo:rustc-env=MARQUEE_BUILD_GIT_BRANCH={branch}");
    }
}
