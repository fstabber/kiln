//! Compare working trees at the start and end of an agent turn without
//! staging files or writing snapshot objects into the repository.

use super::{checked, git, git_path, resolve, FileChange};
use kiln_core::TurnChanges;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_PATCH: usize = 256 * 1024;
const HEAD_HISTORY: &str = "-128";

pub struct Capture {
    temporary: tempfile::TempDir,
    root: PathBuf,
    objects: PathBuf,
    before: String,
    head: String,
    previous_log: Vec<String>,
    baseline_dirty: bool,
}

impl Capture {
    pub fn start(root: &Path) -> io::Result<Self> {
        let root = git_path(root, "--show-toplevel")?;
        let head = resolve(&root, "HEAD")?;
        let objects = git_internal_path(&root, "objects")?;
        let temporary = tempfile::tempdir()?;
        std::fs::create_dir(temporary.path().join("objects"))?;
        let index = git_internal_path(&root, "index")?;
        if index.is_file() {
            std::fs::copy(index, temporary.path().join("index"))?;
        }
        let previous_log = reflog(&root)?;
        let mut capture = Self {
            temporary,
            root,
            objects,
            before: String::new(),
            head,
            previous_log,
            baseline_dirty: false,
        };
        capture.before = capture.tree()?;
        let tree = checked(git(&capture.root, &["rev-parse", "HEAD^{tree}"])?)?;
        capture.baseline_dirty = capture.before != String::from_utf8_lossy(&tree).trim();
        Ok(capture)
    }

    pub fn finish(self, prompt: String) -> io::Result<TurnChanges> {
        let head = resolve(&self.root, "HEAD")?;
        let entries = reflog(&self.root)?;
        let events = if self.previous_log.is_empty() || entries == self.previous_log {
            &[][..]
        } else {
            let count = (0..entries.len())
                .find(|&index| {
                    let remainder = &entries[index..];
                    remainder.len() <= self.previous_log.len()
                        && self.previous_log.starts_with(remainder)
                })
                .ok_or_else(|| {
                    io::Error::other("The checkout's history changed during the turn.")
                })?;
            &entries[..count]
        };
        let external = |entry: &String| {
            let action = entry.split_once(' ').map_or("", |(_, action)| action);
            [
                "pull ",
                "pull:",
                "merge ",
                "merge:",
                "commit (merge):",
                "rebase ",
                "checkout:",
                "reset:",
            ]
            .iter()
            .any(|prefix| action.starts_with(prefix))
        };
        let latest_external = events.iter().find(|entry| external(entry));
        let mut files = Vec::new();
        let mut remaining = MAX_PATCH;
        let mut truncated = false;
        let base = if let Some(incoming) = latest_external {
            let (incoming_head, action) = incoming.split_once(' ').ok_or_else(|| {
                io::Error::other("Git did not identify the new checkout revision.")
            })?;
            let first_external = events
                .iter()
                .position(|event| event == incoming)
                .unwrap_or_default();
            if self.baseline_dirty
                || events[first_external..]
                    .iter()
                    .any(|event| !external(event))
            {
                return Err(io::Error::other("Git changed the baseline after local edits. This turn's changes could not be isolated."));
            }
            if action.starts_with("commit (merge):")
                || action.starts_with("merge ")
                || action.starts_with("pull")
            {
                self.capture_merge_resolutions(
                    incoming_head,
                    &mut files,
                    &mut remaining,
                    &mut truncated,
                )?;
            }
            incoming_head.to_owned()
        } else if head != self.head && events.is_empty() {
            return Err(io::Error::other(
                "Git could not identify how HEAD changed during this turn.",
            ));
        } else {
            self.before.clone()
        };
        let after = self.tree()?;
        let paths = self.diff(&base, &after, &["--name-only", "-z"])?;
        for path in paths
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
        {
            let path = std::str::from_utf8(path).map_err(io::Error::other)?;
            // Literal pathspecs keep filenames containing glob characters distinct.
            let patch = self.diff(&base, &after, &["--patch", "--", path])?;
            let patch = String::from_utf8_lossy(&patch);
            if patch.len() + path.len() > remaining {
                truncated = true;
                break;
            }
            remaining -= patch.len() + path.len();
            if let Some(file) = files.iter_mut().find(|file| file.path == path) {
                file.lines.extend(patch.lines().map(str::to_owned));
            } else {
                files.push(FileChange {
                    path: path.into(),
                    lines: patch.lines().map(str::to_owned).collect(),
                });
            }
        }
        Ok(TurnChanges {
            id: 0,
            prompt,
            files,
            truncated,
        })
    }

    fn capture_merge_resolutions(
        &self,
        commit: &str,
        files: &mut Vec<FileChange>,
        remaining: &mut usize,
        truncated: &mut bool,
    ) -> io::Result<()> {
        let parents = checked(git(&self.root, &["rev-list", "--parents", "-n1", commit])?)?;
        if parents.split(|byte| *byte == b' ').count() != 3 {
            return Ok(());
        }
        let show = |args: &[&str]| {
            checked(
                self.command()
                    .args([
                        "show",
                        "--format=",
                        "--remerge-diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-color",
                    ])
                    .args(args)
                    .output()?,
            )
        };
        let paths = show(&["--name-only", "-z", commit])?;
        for path in paths
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
        {
            let path = std::str::from_utf8(path).map_err(io::Error::other)?;
            let patch = show(&[commit, "--", path])?;
            let patch = String::from_utf8_lossy(&patch);
            if patch.len() + path.len() > *remaining {
                *truncated = true;
                break;
            }
            *remaining -= patch.len() + path.len();
            files.push(FileChange {
                path: path.into(),
                lines: patch.lines().map(str::to_owned).collect(),
            });
        }
        Ok(())
    }

    fn command(&self) -> Command {
        let mut command = crate::process::command("git");
        command
            .current_dir(&self.root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("GIT_INDEX_FILE", self.temporary.path().join("index"))
            .env(
                "GIT_OBJECT_DIRECTORY",
                self.temporary.path().join("objects"),
            )
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.objects)
            .args([
                "--literal-pathspecs",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.splitIndex=false",
            ]);
        command
    }

    fn tree(&self) -> io::Result<String> {
        if !self.temporary.path().join("index").is_file() {
            checked(self.command().args(["read-tree", "HEAD"]).output()?)?;
        }
        let mut add = self.command();
        // Capturing review data never runs external clean/process filters.
        let filters = git(
            &self.root,
            &[
                "config",
                "--name-only",
                "--get-regexp",
                r"^filter\..*\.(clean|process|required)$",
            ],
        )?;
        for key in String::from_utf8_lossy(&filters.stdout).lines() {
            let value = if key.ends_with(".required") {
                "false"
            } else {
                ""
            };
            add.args(["-c", &format!("{key}={value}")]);
        }
        checked(add.args(["add", "--all", "--", "."]).output()?)?;
        let tree = checked(self.command().arg("write-tree").output()?)?;
        Ok(String::from_utf8_lossy(&tree).trim().to_owned())
    }

    fn diff(&self, base: &str, tip: &str, extra: &[&str]) -> io::Result<Vec<u8>> {
        let mut command = self.command();
        command.args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
        ]);
        let (options, paths) = extra.split_at(
            extra
                .iter()
                .position(|&arg| arg == "--")
                .unwrap_or(extra.len()),
        );
        checked(
            command
                .args(options)
                .args([base, tip])
                .args(paths)
                .output()?,
        )
    }
}

fn git_internal_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    let output = checked(git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", name],
    )?)?;
    Ok(PathBuf::from(
        String::from_utf8(output)
            .map_err(io::Error::other)?
            .trim_end_matches('\n'),
    ))
}

fn reflog(root: &Path) -> io::Result<Vec<String>> {
    let output = checked(git(
        root,
        &["reflog", "show", HEAD_HISTORY, "--format=%H %gs", "HEAD"],
    )?)?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, args: &[&str]) {
        checked(git(root, args).unwrap()).unwrap();
    }

    fn repository() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        run(root, &["init", "-qb", "main"]);
        run(root, &["config", "user.name", "Kiln Test"]);
        run(root, &["config", "user.email", "kiln@example.test"]);
        std::fs::write(root.join("file"), "first\nold\n").unwrap();
        run(root, &["add", "file"]);
        run(root, &["commit", "-qm", "Initial"]);
        temp
    }

    #[test]
    fn turn_changes_include_commits_and_unstaged_edits_but_exclude_prior_changes() {
        let temp = repository();
        let root = temp.path();
        std::fs::write(root.join("file"), "first\npre-existing\n").unwrap();
        let capture = Capture::start(root).unwrap();
        std::fs::write(root.join("file"), "next\npre-existing\n").unwrap();
        run(root, &["commit", "-qam", "Edit during turn"]);
        std::fs::write(root.join("untracked"), "new file\n").unwrap();
        let changes = capture.finish("Make changes".into()).unwrap();
        assert_eq!(
            changes
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["file", "untracked"]
        );
        let lines = &changes.files[0].lines;
        assert!(lines.iter().any(|line| line == "+next"));
        assert!(!lines.iter().any(|line| line == "+pre-existing"));
        assert!(
            checked(git(root, &["diff", "--cached", "--name-only"]).unwrap())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn turn_changes_exclude_an_incoming_fast_forward() {
        let temp = repository();
        let root = temp.path();
        run(root, &["checkout", "-qb", "incoming"]);
        std::fs::write(root.join("theirs"), "other work\n").unwrap();
        run(root, &["add", "theirs"]);
        run(root, &["commit", "-qm", "Incoming commit"]);
        run(root, &["checkout", "-q", "main"]);
        let capture = Capture::start(root).unwrap();
        run(root, &["merge", "--ff-only", "incoming"]);
        std::fs::write(root.join("file"), "edited during the turn\n").unwrap();
        let changes = capture.finish("Update and edit".into()).unwrap();
        assert_eq!(changes.files.len(), 1);
        assert_eq!(changes.files[0].path, "file");
    }
    #[test]
    fn turn_changes_capture_a_manual_merge_resolution() {
        let temp = repository();
        let root = temp.path();
        run(root, &["checkout", "-qb", "incoming"]);
        std::fs::write(root.join("file"), "first\ntheirs\n").unwrap();
        std::fs::write(root.join("incoming-only"), "unrelated\n").unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", "Incoming commit"]);
        run(root, &["checkout", "-q", "main"]);
        std::fs::write(root.join("file"), "first\nours\n").unwrap();
        run(root, &["commit", "-qam", "Local commit"]);
        let capture = Capture::start(root).unwrap();
        assert!(!git(root, &["merge", "incoming"]).unwrap().status.success());
        std::fs::write(root.join("file"), "first\nresolved\n").unwrap();
        run(root, &["add", "file"]);
        run(root, &["commit", "-qm", "Resolve conflict"]);
        let changes = capture.finish("Resolve conflict".into()).unwrap();
        assert_eq!(changes.files.len(), 1);
        assert!(changes.files[0]
            .lines
            .iter()
            .any(|line| line == "+resolved"));
    }
}
