//! Removal of temporary files when the process is interrupted.
//!
//! Library writers create temporaries named with
//! [`osmic_core::fs::temp_file_prefix`] next to their outputs and remove
//! them on drop — but destructors do not run when a signal terminates the
//! process. The handler installed here (SIGINT, SIGTERM and SIGHUP on
//! Unix; console events on Windows) deletes this process's temporaries in
//! every registered directory, then exits with the shell's status for the
//! signal: 128 + its number (130 for Ctrl-C, 143 for SIGTERM). A second
//! signal while the cleanup runs exits at once with its own status.
//!
//! Scratch files ([`scratch_file`], such as a `--node-store file:` store)
//! are deleted the same way, and when the run ends.
//!
//! `osmic serve` does not install it: the server handles SIGINT/SIGTERM
//! itself and drains before exiting.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context;

static DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Scratch files (such as a `--node-store file:` store) to delete when the
/// process is interrupted or fails.
static SCRATCH: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Delete `path` when the process is interrupted or fails, and when the
/// returned guard is dropped.
#[must_use = "the file is deleted when the guard is dropped"]
pub fn scratch_file(path: impl Into<PathBuf>) -> ScratchFile {
    let path = path.into();
    if let Ok(mut files) = SCRATCH.lock() {
        files.push(path.clone());
    }
    ScratchFile(path)
}

/// Deletes a scratch file on drop; see [`scratch_file`].
#[derive(Debug)]
pub struct ScratchFile(PathBuf);

impl Drop for ScratchFile {
    fn drop(&mut self) {
        if let Ok(mut files) = SCRATCH.lock() {
            files.retain(|f| f != &self.0);
        }
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Watch `dir` for this process's temporary files.
pub fn register_dir(dir: impl Into<PathBuf>) {
    if let Ok(mut dirs) = DIRS.lock() {
        dirs.push(dir.into());
    }
}

/// Watch the directory where the temporary file for `output` will be
/// created (see [`osmic_core::fs::temp_dir_for`]) and return it.
pub fn register_output(output: &Path) -> anyhow::Result<PathBuf> {
    let dir = osmic_core::fs::temp_dir_for(output)
        .with_context(|| format!("resolving {}", output.display()))?;
    register_dir(dir.clone());
    Ok(dir)
}

/// Delete the registered scratch files.
fn remove_scratch_files() {
    if let Ok(files) = SCRATCH.lock() {
        for file in files.iter() {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Delete this process's temporary files and directories in every
/// registered directory, and the registered scratch files.
pub fn remove_temporaries() {
    remove_scratch_files();
    if let Ok(dirs) = DIRS.lock() {
        remove_temporaries_in(&dirs, std::process::id());
    }
}

/// Delete temporaries of process `pid` in `dirs`.
fn remove_temporaries_in(dirs: &[PathBuf], pid: u32) {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !osmic_core::fs::is_temp_file_of(&name.to_string_lossy(), pid) {
                continue;
            }
            let path = entry.path();
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
}

/// Remove temporaries and exit with `status`.
fn interrupted(status: i32) -> ! {
    eprintln!("\ninterrupted; removing temporary files");
    remove_temporaries();
    std::process::exit(status);
}

/// Exit status after `signal`, as shells report it.
#[cfg(unix)]
fn exit_status(signal: i32) -> i32 {
    128 + signal
}

/// Run `cleanup` (which should exit) with the status for the first signal
/// of `signals`; a second signal while it runs calls `exit` at once with
/// the status for that signal, so a stuck or slow cleanup can be cut short.
#[cfg(unix)]
fn on_signals(
    mut signals: impl Iterator<Item = i32>,
    cleanup: impl FnOnce(i32) + Send + 'static,
    exit: impl FnOnce(i32),
) {
    let Some(first) = signals.next() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("osmic-cleanup".into())
        .spawn(move || cleanup(exit_status(first)));
    if spawned.is_err() {
        // No thread to clean up in: nothing to wait for.
        exit(exit_status(first));
        return;
    }
    if let Some(again) = signals.next() {
        exit(exit_status(again));
    }
}

/// Install the interrupt handler (once, at startup).
#[cfg(unix)]
pub fn install() {
    use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM};

    let mut signals = match signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP]) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "could not install the interrupt handler");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("osmic-signals".into())
        .spawn(move || {
            on_signals(
                signals.forever(),
                |s| interrupted(s),
                |s| std::process::exit(s),
            );
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not start the interrupt handler");
    }
}

/// Install the interrupt handler (once, at startup).
#[cfg(not(unix))]
pub fn install() {
    // Console events (Ctrl-C, Ctrl-Break, closing the window) are reported
    // as an interrupt.
    if let Err(e) = ctrlc::set_handler(|| interrupted(130)) {
        tracing::warn!(error = %e, "could not install the interrupt handler");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn exit_status_follows_the_shell_convention() {
        use signal_hook::consts::signal::{SIGINT, SIGTERM};
        assert_eq!(exit_status(SIGINT), 130);
        assert_eq!(exit_status(SIGTERM), 143);
    }

    #[cfg(unix)]
    #[test]
    fn a_second_signal_exits_while_cleanup_runs() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (release, blocked) = mpsc::channel::<()>();
        let (started_tx, started) = mpsc::channel::<i32>();
        let (signal_tx, signal_rx) = mpsc::channel::<i32>();
        let (exit_tx, exited) = mpsc::channel::<i32>();
        let watcher = std::thread::spawn(move || {
            on_signals(
                signal_rx.into_iter(),
                move |status| {
                    started_tx.send(status).expect("started");
                    // Cleanup that never finishes by itself.
                    let _ = blocked.recv();
                },
                move |status| exit_tx.send(status).expect("exit"),
            );
        });
        signal_tx.send(2).expect("first");
        assert_eq!(started.recv_timeout(Duration::from_secs(5)), Ok(130));
        assert!(
            exited.try_recv().is_err(),
            "the first signal only cleans up"
        );
        signal_tx.send(15).expect("second");
        assert_eq!(exited.recv_timeout(Duration::from_secs(5)), Ok(143));
        watcher.join().expect("watcher");
        drop(release);
    }

    #[test]
    fn scratch_files_are_removed_on_drop_and_on_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dropped = dir.path().join("dropped.bin");
        let failed = dir.path().join("failed.bin");
        std::fs::write(&dropped, b"x").expect("write");
        std::fs::write(&failed, b"x").expect("write");
        drop(scratch_file(&dropped));
        assert!(!dropped.exists());
        let guard = scratch_file(&failed);
        remove_scratch_files();
        assert!(!failed.exists());
        drop(guard);
    }

    #[test]
    fn bare_output_names_register_the_current_directory() {
        assert_eq!(
            register_output(Path::new("planet.osm.pbf")).expect("register"),
            Path::new(".")
        );
        assert!(
            DIRS.lock()
                .expect("dirs")
                .iter()
                .any(|d| d == Path::new("."))
        );
    }

    #[test]
    fn removes_only_this_process_temporaries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mine = dir.path().join(format!(
            "{}x.pmtiles.tmp",
            osmic_core::fs::temp_file_prefix()
        ));
        let mine_dir = dir
            .path()
            .join(format!("{}sort", osmic_core::fs::temp_file_prefix()));
        let other = dir.path().join(".osmic-1-x.tmp");
        let output = dir.path().join("out.pmtiles");
        std::fs::write(&mine, b"x").expect("write");
        std::fs::create_dir(&mine_dir).expect("mkdir");
        std::fs::write(&other, b"x").expect("write");
        std::fs::write(&output, b"x").expect("write");
        remove_temporaries_in(&[dir.path().to_path_buf()], std::process::id());
        assert!(!mine.exists() && !mine_dir.exists());
        assert!(other.exists() && output.exists());
    }
}
