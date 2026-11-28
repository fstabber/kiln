//! Read-only snapshots of a checkout relative to HEAD, including new files.
use std::{
    io,
    path::Path,
    process::{Command, Output},
};

#[derive(Debug)]
pub struct FileChange {
    pub path: String,
    pub lines: Vec<String>,
}

fn git(root: &Path, args: &[&str]) -> io::Result<Output> {
    Command::new("git")
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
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

pub fn read(root: &Path) -> io::Result<Vec<FileChange>> {
    checked(git(root, &["rev-parse", "--show-toplevel"])?)?;
    let head = git(root, &["rev-parse", "--verify", "HEAD"])?
        .status
        .success();
    let base = if head {
        "HEAD"
    } else {
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    };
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
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--no-color",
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

#[cfg(test)]
mod tests {
    use super::*;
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
