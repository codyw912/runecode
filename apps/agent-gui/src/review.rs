use crossbeam_channel::{Receiver, bounded};
use opencode_code_view::DiffDocState;
use rune::Waker;
use rune_kit::diff::FileDiff;
use std::{io::Read, path::PathBuf, process::Stdio};

pub struct Review {
    pub open: bool,
    pub document: DiffDocState,
    pub status: String,
    reading: Option<Receiver<Result<(bool, opencode_code_view::PreparedDiffDoc), String>>>,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            open: false,
            document: DiffDocState::new(Vec::new()),
            status: String::new(),
            reading: None,
        }
    }
}
impl Review {
    pub fn refresh(&mut self, cwd: PathBuf, wake: Waker) {
        if self.reading.is_some() {
            return;
        }
        let (tx, rx) = bounded(1);
        self.reading = Some(rx);
        self.status = "Reading tracked changes…".into();
        std::thread::spawn(move || {
            let _ = tx.send(
                read(cwd).map(|files| (files.is_empty(), DiffDocState::new(files).into_prepared())),
            );
            wake();
        });
    }
    pub fn poll(&mut self) -> bool {
        let Some(result) = self.reading.as_ref().and_then(|r| r.try_recv().ok()) else {
            return false;
        };
        self.reading = None;
        match result {
            Ok((empty, doc)) => {
                self.status = if empty {
                    "No tracked changes".into()
                } else {
                    String::new()
                };
                self.document = doc.into_state();
            }
            Err(e) => {
                self.status = e;
                self.document.set_files(Vec::new());
            }
        }
        true
    }
}

fn read(cwd: PathBuf) -> Result<Vec<FileDiff>, String> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    // HEAD includes the index and the working tree. An unborn repository uses its empty tree.
    let head = crate::protocol::background("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(&cwd)
        .output()
        .map_err(|e| e.to_string())?;
    let base = if head.status.success() {
        String::from("HEAD")
    } else {
        let tree = crate::protocol::background("git")
            .args(["hash-object", "-t", "tree", "--stdin"])
            .stdin(Stdio::null())
            .current_dir(&cwd)
            .output()
            .map_err(|e| e.to_string())?;
        if !tree.status.success() {
            return Err("Could not read the repository".into());
        }
        String::from_utf8(tree.stdout)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned()
    };
    let mut git = crate::protocol::background("git")
        .args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &base,
            "--",
            ".",
        ])
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let read = git
        .stdout
        .take()
        .ok_or("Missing Git output")?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > LIMIT {
        let _ = git.kill();
    }
    let status = git.wait().map_err(|e| e.to_string())?;
    read.map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("Tracked changes exceed the 8 MiB review limit".into());
    }
    if !status.success() {
        return Err("Git could not read tracked changes in this project".into());
    }
    Ok(rune_kit::diff::parse(&String::from_utf8_lossy(&bytes)))
}
