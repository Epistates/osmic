pub mod extract;
pub mod inspect;
pub mod serve;
pub mod tiles;
pub mod update;

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use osmic_osm::NodeStorage;

/// Fail early (before hours of work) if `path` cannot be written: it is a
/// directory, it already exists and `force` is off, it is the same file as
/// one of `others` (named for the message: the input, the style, ...), its
/// directory does not exist, or that directory is not writable.
pub fn check_output(path: &Path, force: bool, others: &[(&str, &Path)]) -> anyhow::Result<()> {
    if path.is_dir() {
        bail!("output {} is a directory", path.display());
    }
    if let Some((name, _)) = others.iter().find(|(_, other)| same_file(path, other)) {
        bail!("output {} is the same file as the {name}", path.display());
    }
    if path.exists() && !force {
        bail!(
            "{} already exists (pass --force to overwrite)",
            path.display()
        );
    }
    // Through symbolic links: the temporary goes next to the real file.
    let dir = crate::cleanup::register_output(path)?;
    if !dir.is_dir() {
        bail!("output directory {} does not exist", dir.display());
    }
    // The writer needs a temporary file there; learn now if it cannot.
    osmic_core::fs::temp_file_for(path)
        .with_context(|| format!("output directory {} is not writable", dir.display()))?;
    Ok(())
}

/// Whether `a` and `b` name the same file, existing or not (through
/// symbolic links and relative spellings).
fn same_file(a: &Path, b: &Path) -> bool {
    /// The absolute path with links resolved; a file that does not exist
    /// yet is its resolved directory plus its name.
    fn resolved(path: &Path) -> Option<PathBuf> {
        if let Ok(p) = std::fs::canonicalize(path) {
            return Some(p);
        }
        let dir = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        Some(std::fs::canonicalize(dir).ok()?.join(path.file_name()?))
    }
    match (resolved(a), resolved(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// The `--node-store file:PATH` store is scratch space, recreated on every
/// run. Refuse to wipe an existing `path` without `force`, and delete the
/// store when the returned guard is dropped (or the process is
/// interrupted). `None` for the in-memory stores.
pub fn claim_node_store(
    store: &NodeStorage,
    force: bool,
) -> anyhow::Result<Option<crate::cleanup::ScratchFile>> {
    let NodeStorage::DenseFile { path, .. } = store else {
        return Ok(None);
    };
    if std::fs::symlink_metadata(path).is_ok() && !force {
        bail!(
            "node store {} already exists; it is recreated on every run \
             (pass --force to replace it)",
            path.display()
        );
    }
    let dir = osmic_core::fs::temp_dir_for(path)
        .with_context(|| format!("resolving {}", path.display()))?;
    if !dir.is_dir() {
        bail!("node store directory {} does not exist", dir.display());
    }
    Ok(Some(crate::cleanup::scratch_file(path)))
}

/// Write a small file atomically (temp file + rename).
pub fn write_file(path: &Path, bytes: &[u8], force: bool) -> anyhow::Result<()> {
    check_output(path, force, &[])?;
    let mut temp = osmic_core::fs::temp_file_for(path)
        .with_context(|| format!("creating a temporary file next to {}", path.display()))?;
    temp.write_all(bytes)?;
    osmic_core::fs::persist(temp, path, force)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Thousands separators for counts.
pub fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(fmt_count(0), "0");
        assert_eq!(fmt_count(1234567), "1,234,567");
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(3 << 20), "3.0 MiB");
    }

    #[test]
    fn output_checks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("a.txt");
        write_file(&p, b"one", false).expect("write");
        assert!(write_file(&p, b"two", false).is_err());
        write_file(&p, b"two", true).expect("force");
        assert_eq!(std::fs::read(&p).expect("read"), b"two");
        assert!(check_output(&dir.path().join("missing/x"), false, &[]).is_err());
    }

    #[test]
    fn outputs_that_cannot_work_are_refused_up_front() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("in.pbf");
        std::fs::write(&input, b"x").expect("write");
        let others = [("input", input.as_path())];
        // A directory, even with --force.
        let err = check_output(dir.path(), true, &[]).expect_err("directory");
        assert!(err.to_string().contains("is a directory"), "{err}");
        // The input itself, even with --force (it would destroy it) and
        // through a different spelling of the path.
        let err = check_output(&input, true, &others).expect_err("input");
        assert!(err.to_string().contains("same file as the input"), "{err}");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        let indirect = dir.path().join("./sub/../in.pbf");
        assert!(check_output(&indirect, true, &others).is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("link.pbf");
            std::os::unix::fs::symlink(&input, &link).expect("symlink");
            assert!(check_output(&link, true, &others).is_err(), "symlink");
        }
        // Two outputs that do not exist yet can still collide.
        let new = dir.path().join("sub/../new.csv");
        let others = [("style", dir.path().join("new.csv"))];
        let others: Vec<_> = others.iter().map(|(n, p)| (*n, p.as_path())).collect();
        assert!(check_output(&new, false, &others).is_err());
        // Another path is fine.
        check_output(&dir.path().join("other.csv"), false, &others).expect("fine");
    }

    #[cfg(unix)]
    #[test]
    fn an_unwritable_output_directory_is_refused_up_front() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).expect("mkdir");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let result = check_output(&locked.join("out.csv"), false, &[]);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        // root ignores permissions.
        if std::fs::write(locked.join("probe"), b"").is_err() {
            let err = result.expect_err("read-only directory");
            assert!(err.to_string().contains("not writable"), "{err}");
        }
    }
}
