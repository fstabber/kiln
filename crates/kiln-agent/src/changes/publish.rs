//! Push a checkout's branch and open or read its pull request, with the user's
//! own `git`, `gh` and `glab` and their existing credentials. Kiln stores no
//! tokens and never force-pushes.

use super::{checked, git, git_path};
use kiln_core::pull_request::{Checks, Merge, PullState, Review, State};
use serde_json::Value;
use std::io;
use std::path::Path;
use std::process::Output;

/// Where the code is hosted, which decides the tool that opens pull requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    GitHub,
    GitLab,
    Other,
}

impl Host {
    fn of(url: &str) -> Self {
        match remote_slug(url)
            .map(|(host, _)| host.to_ascii_lowercase())
            .as_deref()
        {
            Some("github.com" | "ssh.github.com") => Self::GitHub,
            Some("gitlab.com" | "altssh.gitlab.com") => Self::GitLab,
            _ if url.contains("/-/merge_requests/") => Self::GitLab,
            _ => Self::Other,
        }
    }

    /// The command line tool for this host's pull requests.
    pub fn tool(self) -> Option<&'static str> {
        match self {
            Host::GitHub => Some("gh"),
            Host::GitLab => Some("glab"),
            Host::Other => None,
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Host::GitLab => "merge request",
            _ => "pull request",
        }
    }
}

fn remote_slug(url: &str) -> Option<(&str, &str)> {
    let (authority, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => url.split_once(':')?,
    };
    let host = authority.rsplit('@').next()?.split(':').next()?;
    let path = path
        .trim_start_matches('/')
        .trim_end_matches('/')
        .trim_end_matches(".git");
    let (owner, repository) = path.rsplit_once('/')?;
    if host.is_empty()
        || owner.is_empty()
        || repository.is_empty()
        || !path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_./".contains(&byte))
    {
        return None;
    }
    Some((host, path))
}

/// What pushing the checkout would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushPlan {
    pub branch: String,
    pub remote: String,
    remote_url: String,
    push_url: String,
    pub host: Host,
    /// The branch's upstream, such as `origin/feature`; `None` before its first push.
    pub upstream: Option<String>,
    /// The remote's default branch, which pull requests merge into.
    pub default_branch: Option<String>,
    /// Commits the upstream does not have yet; every commit before a first push.
    pub ahead: usize,
}

impl PushPlan {
    /// The branch is the remote's default branch, so a pull request would merge it into itself.
    pub fn on_default_branch(&self) -> bool {
        self.default_branch.as_deref() == Some(self.branch.as_str())
    }
}

fn text(output: Output) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&checked(output)?).trim().to_owned())
}

fn optional(root: &Path, args: &[&str]) -> io::Result<Option<String>> {
    let output = git(root, args)?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty()))
}

pub fn push_plan(root: &Path) -> io::Result<PushPlan> {
    let root = git_path(root, "--show-toplevel")?;
    let Some(branch) = optional(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"])? else {
        return Err(io::Error::other(
            "HEAD is detached. Check out a branch before pushing.",
        ));
    };
    let remotes = text(git(&root, &["remote"])?)?;
    let configured = optional(&root, &["config", &format!("branch.{branch}.remote")])?
        .filter(|remote| remotes.lines().any(|r| r == remote));
    let Some(remote) = configured.or_else(|| {
        remotes
            .lines()
            .find(|r| *r == "origin")
            .or_else(|| remotes.lines().next())
            .map(str::to_owned)
    }) else {
        return Err(io::Error::other(format!(
            "This repository has no remote to push to. Add one, then try again:\n  git remote add origin <url>\n  git push -u origin {branch}"
        )));
    };
    let url = text(git(&root, &["remote", "get-url", &remote])?)?;
    let push_url = text(git(
        &root,
        &["remote", "get-url", "--push", "--all", &remote],
    )?)?;
    if push_url.lines().count() != 1 {
        return Err(io::Error::other(
            "This remote has several push URLs. Push to the intended destination from Git.",
        ));
    }
    let upstream = optional(
        &root,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )?;
    let default_branch = optional(
        &root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ],
    )?
    .and_then(|name| name.strip_prefix(&format!("{remote}/")).map(str::to_owned))
    .or_else(|| {
        ["main", "master"]
            .into_iter()
            .find(|name| {
                git(
                    &root,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("refs/remotes/{remote}/{name}"),
                    ],
                )
                .is_ok_and(|output| output.status.success())
            })
            .map(str::to_owned)
    });
    let range = match &upstream {
        Some(upstream) => format!("{upstream}..HEAD"),
        None => "HEAD".to_owned(),
    };
    let mut count = vec!["rev-list", "--count", range.as_str()];
    // Before a first push, count what the remote has nowhere.
    let exclude = format!("--remotes={remote}");
    if upstream.is_none() {
        count.extend(["--not", exclude.as_str()]);
    }
    let ahead = optional(&root, &count)?
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    Ok(PushPlan {
        host: Host::of(&push_url),
        remote_url: url,
        push_url,
        branch,
        remote,
        upstream,
        default_branch,
        ahead,
    })
}

/// Compare with the base branch shown for this remote when drafting a PR.
pub fn branch_changes(root: &Path, plan: &PushPlan) -> io::Result<Vec<super::FileChange>> {
    let base = plan.default_branch.as_ref().ok_or_else(|| {
        io::Error::other("Choose a remote with a known default branch to draft a pull request.")
    })?;
    super::compare(
        root,
        &super::Comparison::Branch(Some(format!("refs/remotes/{}/{base}", plan.remote))),
    )
}

/// Check the destination again before committing or pushing.
pub fn check_push_plan(root: &Path, plan: &PushPlan) -> io::Result<()> {
    let current = push_plan(root)?;
    if current.branch != plan.branch
        || current.remote != plan.remote
        || current.host != plan.host
        || current.default_branch != plan.default_branch
        || current.remote_url != plan.remote_url
        || current.push_url != plan.push_url
    {
        return Err(io::Error::other(
            "The branch or remote changed. Reopen the form and review the destination.",
        ));
    }
    Ok(())
}

/// Push the planned branch and track it. Never forces, and runs the
/// repository's push hooks; their output comes back in the error.
pub fn push(root: &Path, plan: &PushPlan) -> io::Result<String> {
    let root = git_path(root, "--show-toplevel")?;
    check_push_plan(&root, plan)?;
    let current = optional(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if current.as_deref() != Some(plan.branch.as_str()) {
        return Err(io::Error::other(
            "The checked-out branch changed. Review the checkout and try again.",
        ));
    }
    let output = crate::process::command("git")
        .current_dir(&root)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "push",
            "--no-follow-tags",
            "--set-upstream",
            "--",
            &plan.remote,
        ])
        .arg(format!("refs/heads/{0}:refs/heads/{0}", plan.branch))
        .output()?;
    if output.status.success() {
        return Ok(format!("Pushed {} to {}", plan.branch, plan.remote));
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let hint = if detail.contains("[rejected]") || detail.contains("non-fast-forward") {
        "\nThe remote has commits this branch does not. Pull or rebase, then push again."
    } else if detail.contains("Authentication failed")
        || detail.contains("could not read Username")
        || detail.contains("Permission denied")
    {
        "\nGit could not sign in to the remote. Check that `git push` works in a terminal."
    } else {
        ""
    };
    Err(io::Error::other(format!("Push failed:\n{detail}{hint}")))
}

fn tool(root: &Path, program: &str, args: &[&str]) -> io::Result<Output> {
    crate::process::command(program)
        .current_dir(root)
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::Error::other(format!("{program} is not installed"))
            } else {
                error
            }
        })
}

/// The address at the end of a tool's output, where `gh` and `glab` print it.
fn last_url(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .rev()
        .map(|url| url.trim_end_matches(['.', ',', ')']))
        .find(|url| kiln_core::pull_request::is_pull_request_url(url))
        .map(str::to_owned)
}

/// Open a pull request for the pushed branch and return its address. A pull
/// request that already exists for the branch is returned instead.
pub fn open_pull_request(
    root: &Path,
    plan: &PushPlan,
    title: &str,
    body: &str,
) -> io::Result<String> {
    let root = git_path(root, "--show-toplevel")?;
    let title = title.trim();
    if title.is_empty() {
        return Err(io::Error::other(format!(
            "Enter a {} title.",
            plan.host.noun()
        )));
    }
    let Some(program) = plan.host.tool() else {
        return Err(io::Error::other(format!(
            "Kiln opens pull requests on GitHub with gh and on GitLab with glab. Open one for {} on your host.",
            plan.branch
        )));
    };
    let base = plan.default_branch.clone();
    let mut args: Vec<&str> = match plan.host {
        Host::GitLab => vec![
            "mr",
            "create",
            "--yes",
            "--source-branch",
            &plan.branch,
            "--title",
            title,
            "--description",
            body,
        ],
        _ => vec![
            "pr",
            "create",
            "--head",
            &plan.branch,
            "--title",
            title,
            "--body",
            body,
        ],
    };
    if let Some(base) = &base {
        args.extend([
            if plan.host == Host::GitLab {
                "--target-branch"
            } else {
                "--base"
            },
            base,
        ]);
    }
    let manual = match plan.host {
        Host::GitLab => format!("glab mr create --source-branch {}", plan.branch),
        _ => format!("gh pr create --head {}", plan.branch),
    };
    let url = &plan.push_url;
    let (host, slug) = remote_slug(url)
        .ok_or_else(|| io::Error::other("Could not identify the repository from the push URL."))?;
    let host = match host {
        "ssh.github.com" => "github.com",
        "altssh.gitlab.com" => "gitlab.com",
        host => host,
    };
    let repository = format!("{host}/{slug}");
    args.extend(["--repo", &repository]);
    let output = tool(&root, program, &args).map_err(|error| {
        io::Error::other(format!(
            "{error}. Install it and sign in with `{program} auth login`, or run `{manual}` yourself."
        ))
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        if let Some(url) = last_url(&stdout) {
            return Ok(url);
        }
    } else if stderr.contains("already exists") {
        if let Some(url) = last_url(&stderr) {
            return Ok(url);
        }
    }
    let detail = stderr.trim();
    let hint = if detail.contains("auth login") || detail.contains("not logged") {
        format!("\nSign in with `{program} auth login`, then try again.")
    } else {
        String::new()
    };
    Err(io::Error::other(format!(
        "Could not open the {}:\n{detail}{hint}",
        plan.host.noun()
    )))
}

/// Read a pull request's state with the tool for its host.
pub fn read_pull_request(root: Option<&Path>, url: &str) -> io::Result<PullState> {
    let dir = root.map_or_else(std::env::temp_dir, Path::to_path_buf);
    let host = Host::of(url);
    let (program, args): (&str, Vec<&str>) = match host {
        Host::GitLab => ("glab", vec!["mr", "view", url, "--output", "json"]),
        _ => (
            "gh",
            vec![
                "pr",
                "view",
                url,
                "--json",
                "number,title,state,isDraft,reviewDecision,mergeable,statusCheckRollup",
            ],
        ),
    };
    let output = tool(&dir, program, &args).map_err(|error| {
        io::Error::other(format!(
            "{error}. Install it and sign in with `{program} auth login`."
        ))
    })?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        io::Error::other(format!("{program} answered in an unexpected form: {error}"))
    })?;
    Ok(match host {
        Host::GitLab => gitlab_state(&value),
        _ => github_state(&value),
    })
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn github_state(value: &Value) -> PullState {
    let state = match string(value, "state") {
        "MERGED" => State::Merged,
        "CLOSED" => State::Closed,
        _ if value.get("isDraft").and_then(Value::as_bool) == Some(true) => State::Draft,
        _ => State::Open,
    };
    let review = match string(value, "reviewDecision") {
        "APPROVED" => Review::Approved,
        "CHANGES_REQUESTED" => Review::ChangesRequested,
        "REVIEW_REQUIRED" => Review::Required,
        _ => Review::None,
    };
    let merge = match string(value, "mergeable") {
        "MERGEABLE" => Merge::Clean,
        "CONFLICTING" => Merge::Conflicts,
        _ => Merge::Unknown,
    };
    let mut checks = Checks::default();
    for check in value
        .get("statusCheckRollup")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        // Check runs report a status and conclusion; commit statuses a state.
        let outcome = match string(check, "conclusion") {
            "" => string(check, "state"),
            conclusion => conclusion,
        };
        match outcome {
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => checks.passed += 1,
            "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => checks.failed += 1,
            _ => checks.pending += 1,
        }
    }
    PullState {
        number: value.get("number").and_then(Value::as_u64).unwrap_or(0),
        title: string(value, "title").to_owned(),
        state,
        review,
        merge,
        checks,
    }
}

fn gitlab_state(value: &Value) -> PullState {
    let state = match string(value, "state") {
        "merged" => State::Merged,
        "closed" => State::Closed,
        _ if value.get("draft").and_then(Value::as_bool) == Some(true) => State::Draft,
        _ => State::Open,
    };
    let status = string(value, "detailed_merge_status");
    let review = match status {
        "not_approved" | "requested_changes" => {
            if status == "requested_changes" {
                Review::ChangesRequested
            } else {
                Review::Required
            }
        }
        _ if value.get("approved").and_then(Value::as_bool) == Some(true) => Review::Approved,
        _ => Review::None,
    };
    let merge = if value.get("has_conflicts").and_then(Value::as_bool) == Some(true)
        || status == "conflict"
    {
        Merge::Conflicts
    } else if status == "checking" || status == "unchecked" {
        Merge::Unknown
    } else {
        Merge::Clean
    };
    let pipeline = value
        .get("head_pipeline")
        .or_else(|| value.get("pipeline"))
        .map(|pipeline| string(pipeline, "status"))
        .unwrap_or_default();
    let checks = match pipeline {
        "" => Checks::default(),
        "success" | "skipped" | "manual" => Checks {
            passed: 1,
            ..Checks::default()
        },
        "failed" | "canceled" => Checks {
            failed: 1,
            ..Checks::default()
        },
        _ => Checks {
            pending: 1,
            ..Checks::default()
        },
    };
    PullState {
        number: value.get("iid").and_then(Value::as_u64).unwrap_or(0),
        title: string(value, "title").to_owned(),
        state,
        review,
        merge,
        checks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp() -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "kiln-publish-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    #[test]
    fn plans_pushes_and_never_forces() {
        let temp = temp();
        let remote = temp.0.join("remote.git");
        let work = temp.0.join("work");
        run(&temp.0, &["init", "--bare", "-q", remote.to_str().unwrap()]);
        run(&temp.0, &["init", "-q", work.to_str().unwrap()]);
        fs::write(work.join("file"), "one\n").unwrap();
        run(&work, &["add", "file"]);
        run(&work, &["commit", "-qm", "First"]);
        let error = push_plan(&work).unwrap_err().to_string();
        assert!(error.contains("no remote"), "{error}");

        run(
            &work,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run(&work, &["push", "-q", "-u", "origin", "main"]);
        run(&work, &["remote", "set-head", "origin", "main"]);
        run(&work, &["checkout", "-qb", "feature"]);
        fs::write(work.join("file"), "two\n").unwrap();
        run(&work, &["commit", "-qam", "Second"]);
        let plan = push_plan(&work).unwrap();
        assert_eq!(plan.branch, "feature");
        assert_eq!(plan.remote, "origin");
        assert_eq!(plan.upstream, None);
        assert_eq!(plan.default_branch.as_deref(), Some("main"));
        assert_eq!(plan.ahead, 1);
        assert!(!plan.on_default_branch());
        push(&work, &plan).unwrap();
        let plan = push_plan(&work).unwrap();
        assert_eq!(plan.upstream.as_deref(), Some("origin/feature"));
        assert_eq!(plan.ahead, 0);

        // Someone else moves the remote branch: the push is rejected, not forced.
        let other = temp.0.join("other");
        run(
            &temp.0,
            &[
                "clone",
                "-q",
                "-b",
                "feature",
                remote.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        fs::write(other.join("file"), "theirs\n").unwrap();
        run(&other, &["commit", "-qam", "Theirs"]);
        run(&other, &["push", "-q"]);
        fs::write(work.join("file"), "mine\n").unwrap();
        run(&work, &["commit", "-qam", "Mine"]);
        let error = push(&work, &push_plan(&work).unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains("Pull or rebase"), "{error}");
        assert_eq!(
            run(&other, &["log", "-1", "--format=%s", "origin/feature"]),
            "Theirs"
        );

        run(&work, &["checkout", "-q", "--detach"]);
        assert!(push_plan(&work)
            .unwrap_err()
            .to_string()
            .contains("detached"));
    }

    #[test]
    fn reads_github_and_gitlab_states() {
        let github: Value = serde_json::from_str(
            r#"{"number":4,"title":"Add","state":"OPEN","isDraft":false,"reviewDecision":"APPROVED",
                "mergeable":"CONFLICTING","statusCheckRollup":[
                {"status":"COMPLETED","conclusion":"SUCCESS"},{"status":"IN_PROGRESS","conclusion":""},
                {"state":"FAILURE"}]}"#,
        )
        .unwrap();
        let state = github_state(&github);
        assert_eq!(
            (state.number, state.state, state.review, state.merge),
            (4, State::Open, Review::Approved, Merge::Conflicts)
        );
        assert_eq!(
            state.checks,
            Checks {
                passed: 1,
                failed: 1,
                pending: 1
            }
        );

        let gitlab: Value = serde_json::from_str(
            r#"{"iid":9,"title":"Fix","state":"merged","detailed_merge_status":"mergeable",
                "head_pipeline":{"status":"failed"}}"#,
        )
        .unwrap();
        let state = gitlab_state(&gitlab);
        assert_eq!(
            (state.number, state.state, state.merge),
            (9, State::Merged, Merge::Clean)
        );
        assert_eq!(state.checks.failed, 1);
        assert_eq!(Host::of("git@github.com:a/b.git"), Host::GitHub);
        assert_eq!(
            last_url("Creating…\nhttps://github.com/a/b/pull/3\n").as_deref(),
            Some("https://github.com/a/b/pull/3")
        );
    }
}
