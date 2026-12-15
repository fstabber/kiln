//! Checkout snapshots and commit comparisons, with explicit remote refresh.
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
    process::Output,
};

mod handoff;
pub mod turn;
pub mod publish;
pub use handoff::{
    checkout_status, commit_reviewed, destinations, transfer_commit, CheckoutStatus, Destination,
};

pub use kiln_core::FilePatch as FileChange;

/// Identifies the contents shown in the Uncommitted comparison.
pub fn review_fingerprint(files: &[FileChange]) -> u64 {
    let mut hasher = DefaultHasher::new();
    files.hash(&mut hasher);
    hasher.finish()
}

fn git(root: &Path, args: &[&str]) -> io::Result<Output> {
    crate::process::command("git")
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
}

/// Whether the folder is in a working tree, including nested folders and linked
/// worktrees. Missing Git, inaccessible folders and damaged repositories remain
/// errors rather than being presented as ordinary folders without Git.
pub fn is_work_tree(root: &Path) -> io::Result<bool> {
    let output = git(root, &["rev-parse", "--is-inside-work-tree"])?;
    if output.status.success() {
        return Ok(output.stdout.trim_ascii() == b"true");
    }
    if String::from_utf8_lossy(&output.stderr).starts_with("fatal: not a git repository") {
        return Ok(false);
    }
    checked(output).map(|_| false)
}

/// Initialize Git in an existing folder without changing its files. If another
/// process initialized the folder first, leave that repository alone.
pub fn initialize(root: &Path) -> io::Result<()> {
    if is_work_tree(root)? {
        return Ok(());
    }
    if git(root, &["rev-parse", "--git-dir"])?.status.success() {
        return Err(io::Error::other("This folder contains Git metadata but is not a working tree."));
    }
    checked(crate::process::command("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .args(["-c", "core.hooksPath=/dev/null", "init", "--quiet", "--template="])
        .output()?)?;
    Ok(())
}

fn checked(output: Output) -> io::Result<Vec<u8>> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

/// Uncommitted changes: the working tree against HEAD, including new files.
pub fn read(root: &Path) -> io::Result<Vec<FileChange>> {
    read_working(root, false)
}

fn read_working(root: &Path, ignore_whitespace: bool) -> io::Result<Vec<FileChange>> {
    let head = git(root, &["rev-parse", "--verify", "HEAD"])?
        .status
        .success();
    read_since(root, if head { "HEAD" } else { EMPTY_TREE }, ignore_whitespace)
}

const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// The working tree against `base`, including new files.
fn read_since(root: &Path, base: &str, ignore_whitespace: bool) -> io::Result<Vec<FileChange>> {
    let root = git_path(root, "--show-toplevel")?;
    let root = root.as_path();
    let whitespace = if ignore_whitespace { "--ignore-all-space" } else { "--no-color" };
    let mut paths = checked(git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-renames",
            "--name-only",
            "-z",
            base,
            "--",
        ],
    )?)?;
    let untracked = checked(git(
        root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?)?;
    paths.extend(&untracked);
    let mut files = Vec::new();
    for path in paths.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = std::str::from_utf8(path).map_err(io::Error::other)?;
        let tracked = !untracked.split(|b| *b == 0).any(|p| p == path.as_bytes());
        let output = if tracked {
            git(
                root,
                &[
                    "--literal-pathspecs",
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--no-color",
                    whitespace,
                    "--full-index",
                    base,
                    "--",
                    path,
                ],
            )?
        } else {
            git(
                root,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    whitespace,
                    "--full-index",
                    "--no-index",
                    "--",
                    "/dev/null",
                    path,
                ],
            )?
        };
        // --no-index returns 1 when a file differs.
        if !output.status.success() && !(!tracked && output.status.code() == Some(1)) {
            checked(output)?;
            unreachable!();
        }
        files.push(FileChange {
            path: path.to_owned(),
            lines: String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect(),
        });
    }
    Ok(files)
}

fn git_path(root: &Path, option: &str) -> io::Result<PathBuf> {
    let mut path = checked(git(root, &["rev-parse", "--path-format=absolute", option])?)?;
    if path.last() == Some(&b'\n') {
        path.pop();
    }
    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        Ok(PathBuf::from(OsString::from_vec(path)))
    }
    #[cfg(not(unix))]
    Ok(PathBuf::from(String::from_utf8(path).map_err(io::Error::other)?))
}

/// Only `WorkingTree` and `Branch` include uncommitted files. A `None` ref is chosen automatically: the default branch for `Branch`, the
/// tracking branch for `Incoming` and `Outgoing`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Comparison {
    #[default]
    WorkingTree,
    /// Everything since HEAD left the ref, uncommitted and new files included.
    Branch(Option<String>),
    /// Commits on the ref that HEAD does not have.
    Incoming(Option<String>),
    /// Commits on HEAD that the ref does not have.
    Outgoing(Option<String>),
    Commit(String),
    /// A snapshot stored with the desktop thread.
    Turn(u64),
}

#[derive(Debug, Default)]
pub struct BranchStatus {
    pub refs: Vec<String>,
    pub upstream: Option<String>,
    /// The ref `Comparison::Branch(None)` compares against.
    pub default_base: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub commits: Vec<(String, String)>,
}

pub fn branch_status(root: &Path) -> io::Result<BranchStatus> {
    let refs = list_refs(root)?;
    let upstream = git(
        root,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )?;
    let mut status = BranchStatus {
        refs,
        ..Default::default()
    };
    if upstream.status.success() {
        status.upstream = Some(String::from_utf8_lossy(&upstream.stdout).trim().to_owned());
        let counts = checked(git(
            root,
            &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        )?)?;
        let counts = String::from_utf8_lossy(&counts);
        let mut counts = counts.split_whitespace();
        status.ahead = counts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        status.behind = counts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    }
    status.default_base = default_base(root, &status.refs)?;
    let log = git(root, &["log", "-100", "--format=%H %s"])?;
    if log.status.success() {
        status.commits = String::from_utf8_lossy(&log.stdout)
            .lines()
            .filter_map(|s| s.split_once(' '))
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
    }
    Ok(status)
}

/// Local and remote branches, most recent commit first.
fn list_refs(root: &Path) -> io::Result<Vec<String>> {
    let refs = checked(git(
        root,
        &[
            "for-each-ref",
            "--sort=refname",
            "--sort=-committerdate",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )?)?;
    Ok(String::from_utf8_lossy(&refs)
        .lines()
        .filter(|r| !r.ends_with("/HEAD"))
        .map(str::to_owned)
        .collect())
}

/// The branch to compare with: of the primary remote's default branch, `main`
/// and `master`, the first that exists, preferring the remote copy. When it is
/// the current branch, its upstream stands in.
fn default_base(root: &Path, refs: &[String]) -> io::Result<Option<String>> {
    let has = |r: &str| refs.iter().any(|x| x == r);
    let remotes = checked(git(root, &["remote"])?)?;
    let remotes = String::from_utf8_lossy(&remotes);
    let primary = remotes
        .lines()
        .find(|r| *r == "origin")
        .or_else(|| remotes.lines().next());
    let current = git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let current = String::from_utf8_lossy(&current.stdout).trim().to_owned();
    let mut candidates = vec![];
    if let Some(remote) = primary {
        let head = format!("refs/remotes/{remote}/HEAD");
        let target = git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--symbolic-full-name",
                &head,
            ],
        )?;
        let target = String::from_utf8_lossy(&target.stdout).trim().to_owned();
        if let Some(name) = target.strip_prefix(&format!("refs/remotes/{remote}/")) {
            candidates.push(name.to_owned());
        }
    }
    candidates.extend(["main".to_owned(), "master".to_owned()]);
    for candidate in candidates {
        let remote = primary.map(|p| format!("refs/remotes/{p}/{candidate}"));
        if candidate == current {
            let upstream = git(root, &["rev-parse", "--symbolic-full-name", "@{upstream}"])?;
            let upstream = String::from_utf8_lossy(&upstream.stdout).trim().to_owned();
            if upstream.starts_with("refs/remotes/") {
                return Ok(Some(upstream));
            }
            if let Some(remote) = remote.filter(|r| has(r)) {
                return Ok(Some(remote));
            }
            continue;
        }
        if let Some(remote) = remote.filter(|r| has(r)) {
            return Ok(Some(remote));
        }
        let local = format!("refs/heads/{candidate}");
        if has(&local) {
            return Ok(Some(local));
        }
    }
    Ok(None)
}

/// Explicit user action; remote refs are otherwise only read from local storage.
pub fn fetch(root: &Path) -> io::Result<()> {
    checked(git(root, &["fetch", "--all"])?)?;
    Ok(())
}

fn resolve(root: &Path, reference: &str) -> io::Result<String> {
    let revision = format!("{reference}^{{commit}}");
    Ok(String::from_utf8_lossy(&checked(git(
        root,
        &["rev-parse", "--verify", "--end-of-options", &revision],
    )?)?)
    .trim()
    .to_owned())
}

pub fn compare(root: &Path, comparison: &Comparison) -> io::Result<Vec<FileChange>> {
    compare_with_whitespace(root, comparison, false)
}

pub fn compare_with_whitespace(root: &Path, comparison: &Comparison, ignore_whitespace: bool) -> io::Result<Vec<FileChange>> {
    let whitespace = if ignore_whitespace { "--ignore-all-space" } else { "--no-color" };
    if *comparison == Comparison::WorkingTree {
        return read_working(root, ignore_whitespace);
    }
    if let Comparison::Branch(reference) = comparison {
        let reference = match reference {
            Some(reference) => Some(reference.clone()),
            None => default_base(root, &list_refs(root)?)?,
        };
        // With nothing to compare with, the branch's changes are the uncommitted ones.
        let Some(reference) = reference else {
            return read_working(root, ignore_whitespace);
        };
        let other = resolve(root, &reference)?;
        let base = checked(git(root, &["merge-base", "HEAD", &other])?)?;
        return read_since(root, String::from_utf8_lossy(&base).trim(), ignore_whitespace);
    }
    let head = resolve(root, "HEAD")?;
    let merge_base = |other: &str| -> io::Result<String> {
        Ok(
            String::from_utf8_lossy(&checked(git(root, &["merge-base", &head, other])?)?)
                .trim()
                .to_owned(),
        )
    };
    let (base, tip) = match comparison {
        Comparison::Incoming(reference) | Comparison::Outgoing(reference) => {
            let other = resolve(root, reference.as_deref().unwrap_or("@{upstream}"))?;
            let base = merge_base(&other)?;
            match comparison {
                Comparison::Incoming(_) => (base, other),
                _ => (base, head),
            }
        }
        Comparison::Commit(reference) => {
            let tip = resolve(root, reference)?;
            let parent = git(root, &["rev-parse", "--verify", &format!("{tip}^")])?;
            let base = if parent.status.success() {
                String::from_utf8_lossy(&parent.stdout).trim().to_owned()
            } else {
                EMPTY_TREE.to_owned()
            };
            (base, tip)
        }
        Comparison::WorkingTree | Comparison::Branch(_) => unreachable!(),
        Comparison::Turn(_) => return Err(io::Error::other("Turn changes are read from the thread history.")),
    };
    let paths = checked(git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-renames",
            "--name-only",
            "-z",
            &base,
            &tip,
            "--",
        ],
    )?)?;
    paths
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|path| {
            let path = std::str::from_utf8(path).map_err(io::Error::other)?;
            let output = checked(git(
                root,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--no-color",
                    whitespace,
                    &base,
                    &tip,
                    "--",
                    path,
                ],
            )?)?;
            Ok(FileChange {
                path: path.to_owned(),
                lines: String::from_utf8_lossy(&output)
                    .lines()
                    .map(str::to_owned)
                    .collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialization_preserves_files_and_existing_repositories() {
        let dir = std::env::temp_dir().join(format!("kiln-init-existing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "keep this\n").unwrap();
        initialize(&dir).unwrap();
        assert!(is_work_tree(&dir).unwrap());
        assert_eq!(std::fs::read_to_string(dir.join("notes.txt")).unwrap(), "keep this\n");
        assert_eq!(compare(&dir, &Comparison::WorkingTree).unwrap()[0].path, "notes.txt");

        let config = std::fs::read(dir.join(".git/config")).unwrap();
        initialize(&dir).unwrap();
        assert_eq!(std::fs::read(dir.join(".git/config")).unwrap(), config);
        let nested = dir.join("nested");
        std::fs::create_dir(&nested).unwrap();
        initialize(&nested).unwrap();
        assert!(!nested.join(".git").exists());
        assert!(initialize(&dir.join("notes.txt")).is_err());
        assert!(initialize(&dir.join("missing")).is_err());

        checked(git(&dir, &["init", "--bare", "bare"]).unwrap()).unwrap();
        assert!(initialize(&dir.join("bare")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn detects_working_trees_and_rechecks_after_initialization() {
        let dir = std::env::temp_dir().join(format!("kiln-detect-git-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_work_tree(&dir).unwrap());
        assert!(is_work_tree(&dir.join("missing")).is_err());

        let run = |args: &[&str]| checked(git(&dir, args).unwrap()).unwrap();
        run(&["init", "-b", "main"]);
        assert!(is_work_tree(&dir).unwrap());
        let nested = dir.join("nested/deeper");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(is_work_tree(&nested).unwrap());

        run(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "--allow-empty", "-m", "base"]);
        run(&["worktree", "add", "-b", "linked", "linked"]);
        assert!(dir.join("linked/.git").is_file());
        assert!(is_work_tree(&dir.join("linked")).unwrap());
        assert!(!is_work_tree(&dir.join(".git")).unwrap());

        run(&["init", "--bare", "bare"]);
        assert!(!is_work_tree(&dir.join("bare")).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn branch_comparisons_include_dirty_files_and_upstream_ones_do_not() {
        let dir = std::env::temp_dir().join(format!("kiln-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| checked(git(&dir, args).unwrap()).unwrap();
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.com"]);
        std::fs::write(dir.join("base"), "base\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "base"]);
        assert_eq!(
            compare(&dir, &Comparison::Commit("HEAD".into())).unwrap()[0].path,
            "base"
        );
        run(&["remote", "add", "origin", "."]);
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert!(branch_status(&dir)
            .unwrap()
            .refs
            .contains(&"refs/remotes/origin/main".to_owned()));
        run(&["checkout", "-b", "feature"]);
        std::fs::write(dir.join("feature"), "feature\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "feature"]);
        assert_eq!(
            compare(
                &dir,
                &Comparison::Branch(Some("refs/remotes/origin/main".into()))
            )
            .unwrap()[0]
                .path,
            "feature"
        );
        run(&["checkout", "main"]);
        std::fs::write(dir.join("incoming"), "incoming\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "incoming"]);
        run(&["checkout", "feature"]);
        run(&["branch", "--set-upstream-to=main"]);
        std::fs::write(dir.join("dirty"), "dirty\n").unwrap();
        let status = branch_status(&dir).unwrap();
        assert_eq!((status.ahead, status.behind), (1, 1));
        assert_eq!(
            status.default_base.as_deref(),
            Some("refs/remotes/origin/main")
        );
        let paths = |comparison: Comparison| {
            compare(&dir, &comparison)
                .unwrap()
                .into_iter()
                .map(|f| f.path)
                .collect::<Vec<_>>()
        };
        // The remote copy of main is preferred to the local one.
        assert_eq!(paths(Comparison::Branch(None)), ["feature", "dirty"]);
        assert_eq!(
            compare(&dir, &Comparison::Incoming(Some("refs/heads/main".into()))).unwrap()[0].path,
            "incoming"
        );
        assert_eq!(
            paths(Comparison::Branch(Some("main".into()))),
            ["feature", "dirty"]
        );
        assert_eq!(
            compare(&dir, &Comparison::Incoming(None)).unwrap()[0].path,
            "incoming"
        );
        assert_eq!(
            compare(&dir, &Comparison::Outgoing(None)).unwrap()[0].path,
            "feature"
        );
        assert_eq!(
            compare(&dir, &Comparison::Commit("HEAD".into())).unwrap()[0].path,
            "feature"
        );
        assert_eq!(read(&dir).unwrap()[0].path, "dirty");
        // On the default branch itself, its upstream is the base.
        run(&["checkout", "main"]);
        run(&["branch", "--set-upstream-to=origin/main"]);
        assert_eq!(
            branch_status(&dir).unwrap().default_base.as_deref(),
            Some("refs/remotes/origin/main")
        );
        assert_eq!(paths(Comparison::Branch(None)), ["incoming", "dirty"]);
        run(&["checkout", "feature"]);
        assert!(compare(&dir, &Comparison::Branch(Some("--invalid".into()))).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn snapshots_staged_unstaged_deleted_and_new_files() {
        let dir = std::env::temp_dir().join(format!("kiln-diff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        checked(git(&dir, &["init"]).unwrap()).unwrap();
        std::fs::write(dir.join("tracked"), "before\n").unwrap();
        checked(git(&dir, &["add", "."]).unwrap()).unwrap();
        assert!(read(&dir).unwrap()[0].lines.iter().any(|l| l == "+before"));
        checked(
            git(
                &dir,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "-m",
                    "initial",
                ],
            )
            .unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("tracked"), "staged\n").unwrap();
        checked(git(&dir, &["add", "."]).unwrap()).unwrap();
        std::fs::write(dir.join("tracked"), "after\n").unwrap();
        std::fs::write(dir.join("new file"), "new\n").unwrap();
        let files = read(&dir).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files[0].lines.iter().any(|l| l == "-before"));
        assert!(files[0].lines.iter().any(|l| l == "+after"));
        std::fs::remove_file(dir.join("tracked")).unwrap();
        assert!(read(&dir).unwrap()[0].lines.iter().any(|l| l == "-before"));
        checked(git(&dir, &["add", "-u"]).unwrap()).unwrap();
        assert!(read(&dir).unwrap()[0].lines.iter().any(|l| l == "-before"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
