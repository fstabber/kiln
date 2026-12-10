use super::{checked, git, git_path, read, review_fingerprint};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckoutStatus {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub dirty: bool,
    pub busy: bool,
}

#[derive(Clone, Debug)]
pub struct Destination {
    pub path: PathBuf,
    pub branch: String,
    pub status: CheckoutStatus,
}

fn command(root: &Path) -> std::process::Command {
    let mut command = crate::process::command("git");
    command
        .current_dir(root)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["--literal-pathspecs", "-c", "core.hooksPath=/dev/null"]);
    command
}

pub fn checkout_status(root: &Path) -> io::Result<CheckoutStatus> {
    let root = git_path(root, "--show-toplevel")?;
    let reference = |args: &[&str]| -> io::Result<Option<String>> {
        let output = git(&root, args)?;
        Ok(output.status.success().then(|| {
            String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_owned()
        }))
    };
    let branch = reference(&["symbolic-ref", "--quiet", "HEAD"])?
        .and_then(|reference| reference.strip_prefix("refs/heads/").map(str::to_owned));
    let head = reference(&["rev-parse", "--verify", "HEAD"])?;
    let dirty = !checked(git(
        &root,
        &[
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?)?
    .is_empty();
    let git_dir = git_path(&root, "--absolute-git-dir")?;
    let busy = [
        "CHERRY_PICK_HEAD",
        "MERGE_HEAD",
        "REVERT_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_LOG",
    ]
    .iter()
    .any(|name| git_dir.join(name).exists());
    Ok(CheckoutStatus {
        branch,
        head,
        dirty,
        busy,
    })
}

fn with_paths(root: &Path, args: &[&str], paths: &[&str]) -> io::Result<()> {
    let mut child = command(root)
        .args(args)
        .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().expect("piped stdin");
    let written = paths.iter().try_for_each(|path| {
        input.write_all(path.as_bytes())?;
        input.write_all(b"\0")
    });
    drop(input);
    checked(child.wait_with_output()?)?;
    written
}

/// Commit only the paths in the reviewed working-tree comparison. Git's
/// path-limited commit leaves staged changes to other paths in the index.
pub fn commit_reviewed(
    root: &Path,
    expected: &CheckoutStatus,
    fingerprint: u64,
    message: &str,
) -> io::Result<Option<String>> {
    if message.trim().is_empty() {
        return Err(io::Error::other("Enter a commit message."));
    }
    let root = git_path(root, "--show-toplevel")?;
    let current = checkout_status(&root)?;
    if current.busy || current.branch.is_none() {
        return Err(io::Error::other(
            "Check out a branch and finish any Git operation before committing.",
        ));
    }
    let files = read(&root)?;
    if current.branch != expected.branch
        || current.head != expected.head
        || review_fingerprint(&files) != fingerprint
    {
        return Err(io::Error::other(
            "The checkout changed after review. Review the refreshed diff and try again.",
        ));
    }
    if files.is_empty() {
        return Err(io::Error::other("There are no reviewed changes to commit."));
    }
    let paths: Vec<_> = files.iter().map(|file| file.path.as_str()).collect();
    let untracked = checked(git(
        &root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?)?;
    let new: Vec<_> = paths
        .iter()
        .copied()
        .filter(|path| {
            untracked
                .split(|byte| *byte == 0)
                .any(|entry| entry == path.as_bytes())
        })
        .collect();
    if !new.is_empty() {
        // Git's path-limited commit needs new files to be known to the index.
        with_paths(&root, &["add", "--intent-to-add"], &new)?;
    }
    with_paths(&root, &["commit", "--only", "-m", message.trim()], &paths)?;
    // The commit succeeded even if the checkout became unavailable afterwards.
    let head = git(&root, &["rev-parse", "--verify", "HEAD"])
        .and_then(checked)
        .ok()
        .map(|hash| String::from_utf8_lossy(&hash).trim_end().to_owned());
    Ok(head)
}

pub fn destinations(source: &Path) -> io::Result<Vec<Destination>> {
    let source = git_path(source, "--show-toplevel")?.canonicalize()?;
    let common = git_path(&source, "--git-common-dir")?.canonicalize()?;
    let mut destinations = Vec::new();
    for tree in crate::worktree::list_all(&source)? {
        let Some(branch) = tree.branch else { continue };
        if tree.path == source || tree.changed.is_none() {
            continue;
        }
        if !git_path(&tree.path, "--git-common-dir")
            .and_then(|path| path.canonicalize())
            .is_ok_and(|path| path == common)
        {
            continue;
        }
        let Ok(status) = checkout_status(&tree.path) else {
            continue;
        };
        if status.branch.as_deref() == Some(&branch) && status.head.is_some() {
            destinations.push(Destination {
                path: tree.path,
                branch,
                status,
            });
        }
    }
    Ok(destinations)
}

/// Apply a single commit to the named checkout, keeping Git's conflict state
/// there for the user to resolve or abort.
pub fn transfer_commit(source: &Path, destination: &Destination, hash: &str) -> io::Result<()> {
    if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other(
            "Select a commit from the source checkout.",
        ));
    }
    let source = git_path(source, "--show-toplevel")?.canonicalize()?;
    let path = destination.path.canonicalize()?;
    let same_repository = git_path(&source, "--git-common-dir")?.canonicalize()?
        == git_path(&path, "--git-common-dir")?.canonicalize()?;
    let trees = crate::worktree::list_all(&source)?;
    if !same_repository
        || trees.first().is_none_or(|tree| tree.path == source)
        || path == source
        || !trees
            .iter()
            .any(|tree| tree.path == path && tree.branch.as_deref() == Some(&destination.branch))
    {
        return Err(io::Error::other(
            "Choose another checkout of this repository.",
        ));
    }
    let source_status = checkout_status(&source)?;
    if source_status.branch.is_none()
        || !git(&source, &["merge-base", "--is-ancestor", hash, "HEAD"])?
            .status
            .success()
    {
        return Err(io::Error::other(
            "The selected commit is no longer on the source branch.",
        ));
    }
    let current = checkout_status(&path)?;
    if current.busy {
        return Err(io::Error::other(
            "Finish the Git operation in the destination checkout first.",
        ));
    }
    if current.dirty {
        return Err(io::Error::other(
            "The destination checkout has uncommitted changes.",
        ));
    }
    if current.branch != destination.status.branch || current.head != destination.status.head {
        return Err(io::Error::other(
            "The destination branch changed. Choose the destination again.",
        ));
    }
    if git(&path, &["merge-base", "--is-ancestor", hash, "HEAD"])?
        .status
        .success()
    {
        return Err(io::Error::other(
            "The destination already contains this commit.",
        ));
    }
    let output = command(&path).args(["cherry-pick", hash]).output()?;
    if output.status.success() {
        return Ok(());
    }
    let conflicts = checked(git(&path, &["diff", "--name-only", "--diff-filter=U"])?)?;
    if !conflicts.is_empty() {
        let conflicts = String::from_utf8_lossy(&conflicts);
        return Err(io::Error::other(format!(
            "Conflicts in {}\n{}\nIn {}, resolve and run git cherry-pick --continue, or run git cherry-pick --abort.",
            destination.branch, conflicts.trim_end(), path.display(),
        )));
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "Could not transfer to {}.\n{}",
        destination.branch,
        error.trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("kiln-handoff-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run(root: &Path, args: &[&str]) -> String {
        let out = command(root).args(args).output().unwrap();
        String::from_utf8_lossy(&checked(out).unwrap())
            .trim()
            .to_owned()
    }

    fn repository(root: &Path) {
        run(root, &["init", "-b", "main"]);
        run(root, &["config", "user.name", "Handoff Test"]);
        run(root, &["config", "user.email", "handoff@example.test"]);
        run(root, &["config", "commit.gpgsign", "false"]);
        fs::write(root.join("file"), "base\n").unwrap();
        fs::write(root.join("other"), "base\n").unwrap();
        run(root, &["add", "--all"]);
        run(root, &["commit", "-m", "Base"]);
    }

    #[test]
    fn commits_only_reviewed_worktree_contents() {
        let temp = Temp::new();
        let root = &temp.0;
        repository(root);
        fs::write(root.join("other"), "staged separately\n").unwrap();
        run(root, &["add", "other"]);
        fs::write(root.join("other"), "base\n").unwrap();
        fs::write(root.join("file"), "change\n").unwrap();
        fs::write(root.join(":(glob)*"), "new\n").unwrap();

        let checkout = checkout_status(root).unwrap();
        let fingerprint = review_fingerprint(&read(root).unwrap());
        fs::write(root.join("file"), "change since review\n").unwrap();
        assert!(commit_reviewed(root, &checkout, fingerprint, "Reviewed changes").is_err());
        assert_eq!(checkout_status(root).unwrap().head, checkout.head);

        fs::write(root.join("file"), "change\n").unwrap();
        commit_reviewed(root, &checkout, fingerprint, "Reviewed changes").unwrap();
        assert_eq!(run(root, &["show", "HEAD:file"]), "change");
        assert_eq!(run(root, &["show", "HEAD::(glob)*"]), "new");
        assert_eq!(run(root, &["show", "HEAD:other"]), "base");
        assert_eq!(run(root, &["show", ":other"]), "staged separately");
    }

    #[test]
    fn rejects_dirty_or_changed_destinations_then_transfers_the_selected_commit() {
        let temp = Temp::new();
        let root = &temp.0.join("repo");
        fs::create_dir(root).unwrap();
        repository(root);
        let source = temp.0.join("linked checkout");
        run(
            root,
            &["worktree", "add", "-b", "feature", source.to_str().unwrap()],
        );
        fs::write(source.join("file"), "first\n").unwrap();
        run(&source, &["commit", "-am", "First"]);
        let first = run(&source, &["rev-parse", "HEAD"]);
        fs::write(source.join("other"), "second\n").unwrap();
        run(&source, &["commit", "-am", "Second"]);
        let second = run(&source, &["rev-parse", "HEAD"]);
        let destination = destinations(&source).unwrap().remove(0);

        fs::write(root.join("untracked"), "keep\n").unwrap();
        let error = transfer_commit(&source, &destination, &first).unwrap_err();
        assert!(error.to_string().contains("uncommitted changes"));
        assert_eq!(
            fs::read_to_string(root.join("untracked")).unwrap(),
            "keep\n"
        );
        fs::remove_file(root.join("untracked")).unwrap();
        run(
            root,
            &["commit", "--allow-empty", "-m", "Destination advanced"],
        );
        let error = transfer_commit(&source, &destination, &first).unwrap_err();
        assert!(error.to_string().contains("branch changed"));

        let destination = destinations(&source).unwrap().remove(0);
        transfer_commit(&source, &destination, &first).unwrap();
        assert_eq!(run(root, &["show", "HEAD:file"]), "first");
        assert_eq!(run(root, &["show", "HEAD:other"]), "base");
        assert_eq!(run(&source, &["rev-parse", "HEAD"]), second);
    }

    #[test]
    fn leaves_conflicts_in_the_destination_and_preserves_the_source() {
        let temp = Temp::new();
        let root = temp.0.join("repo");
        fs::create_dir(&root).unwrap();
        repository(&root);
        let source = temp.0.join("worktree");
        run(
            &root,
            &["worktree", "add", "-b", "feature", source.to_str().unwrap()],
        );
        fs::write(source.join("file"), "source\n").unwrap();
        run(&source, &["commit", "-am", "Source edit"]);
        let hash = run(&source, &["rev-parse", "HEAD"]);
        fs::write(root.join("file"), "destination\n").unwrap();
        run(&root, &["commit", "-am", "Destination edit"]);
        let destination = destinations(&source).unwrap().remove(0);

        let error = transfer_commit(&source, &destination, &hash).unwrap_err();
        assert!(error.to_string().contains("Conflicts in main\nfile"));
        assert!(checkout_status(&root).unwrap().busy);
        assert_eq!(run(&source, &["rev-parse", "HEAD"]), hash);
        assert!(!checkout_status(&source).unwrap().dirty);
        run(&root, &["cherry-pick", "--abort"]);
        assert_eq!(
            fs::read_to_string(root.join("file")).unwrap(),
            "destination\n"
        );
    }
}
