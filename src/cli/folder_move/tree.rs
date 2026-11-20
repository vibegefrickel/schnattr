//! The move of one folder tree: one rename on one volume, else a copy, a compare and a delete.

use std::{
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};

use super::Notes;

/// The rename of a folder. A test replaces it to act as two volumes.
pub(super) type Rename = fn(&Path, &Path) -> io::Result<()>;

/// The rename of the file system.
pub(super) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Move the folder `from` to `to`, which does not exist. On one volume, one rename moves it. On
/// two volumes, the copy goes to a part folder next to `to`. After the compare, the part folder
/// becomes `to`, and only then does the move delete `from`. A failed copy deletes the part
/// folder and leaves `from` as it was.
pub(super) fn move_tree(from: &Path, to: &Path, rename: Rename, notes: &mut Notes) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    match rename(from, to) {
        Ok(()) => {
            notes.info(format!("Moved {} to {}.", from.display(), to.display()));
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {}
        Err(e) => {
            return Err(e)
                .with_context(|| format!("rename {} to {}", from.display(), to.display()));
        }
    }
    notes.info(format!(
        "{} is on another volume than {}. Copying it.",
        from.display(),
        to.display()
    ));
    let part = part_folder(to);
    copy_and_compare(from, &part)?;
    fs::rename(&part, to)
        .with_context(|| format!("rename {} to {}", part.display(), to.display()))?;
    notes.info(format!("Copied {} to {}.", from.display(), to.display()));
    match fs::remove_dir_all(from) {
        Ok(()) => notes.info(format!("Deleted {} after the copy.", from.display())),
        Err(e) => notes.warn(format!(
            "The copy in {} is complete, but schnattr cannot delete {}: {e}. Delete it by hand.",
            to.display(),
            from.display()
        )),
    }
    Ok(())
}

/// The folder that holds the copy until the compare found it equal.
fn part_folder(to: &Path) -> PathBuf {
    let mut name = to.as_os_str().to_owned();
    name.push(".part");
    name.into()
}

/// Copy `from` to `part` and compare the two trees. On an error, the function deletes `part`
/// (the copy of an earlier run too), never `from`.
fn copy_and_compare(from: &Path, part: &Path) -> Result<()> {
    remove_part(part)?;
    let copied = copy_tree(from, part)
        .with_context(|| format!("copy {} to {}", from.display(), part.display()))
        .and_then(|()| same_tree(from, part));
    if copied.is_err() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the error of the copy is the one to report, and the next run deletes a part folder that stays"
        )]
        let _ = remove_part(part);
    }
    copied
}

/// Delete the part folder of a copy, if it exists.
fn remove_part(part: &Path) -> Result<()> {
    match fs::remove_dir_all(part) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("delete {}", part.display()))
        }
        _ => Ok(()),
    }
}

/// Copy the folder `from` to `to` with its modes, the times of its files and its links. A
/// socket or a FIFO stays behind: the daemon makes its socket again.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&source, &target)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&source)?, &target)?;
        } else if kind.is_file() {
            copy_file(&source, &target)?;
        }
    }
    // The mode comes last, so that a folder without write access still gets its files.
    fs::set_permissions(to, fs::symlink_metadata(from)?.permissions())
}

/// Copy one file with its mode and its times. The cache trim reads the times.
fn copy_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::copy(source, target)?;
    let meta = fs::metadata(source)?;
    let times = fs::FileTimes::new()
        .set_accessed(meta.accessed()?)
        .set_modified(meta.modified()?);
    fs::File::open(target)?.set_times(times)
}

/// Whether the copy `to` holds each entry of `from`: the same kind, the same mode, the same
/// bytes and the same link targets. A difference is an error that names the entry.
fn same_tree(from: &Path, to: &Path) -> Result<()> {
    let differs = |what: &str| anyhow::anyhow!("the copy of {} differs: {what}", from.display());
    let (source, copy) = (fs::symlink_metadata(from)?, fs::symlink_metadata(to)?);
    if source.permissions() != copy.permissions() {
        return Err(differs("mode"));
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            same_tree(&source, &target)?;
        } else if kind.is_symlink() {
            if fs::read_link(&source)? != fs::read_link(&target)? {
                return Err(differs(&format!("the link {}", source.display())));
            }
        } else if kind.is_file() && !same_file(&source, &target)? {
            return Err(differs(&source.display().to_string()));
        }
    }
    Ok(())
}

/// Whether the files `a` and `b` have the same mode and the same bytes.
fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    let (meta_a, meta_b) = (fs::symlink_metadata(a)?, fs::symlink_metadata(b)?);
    if !meta_b.is_file()
        || meta_a.len() != meta_b.len()
        || meta_a.permissions() != meta_b.permissions()
    {
        return Ok(false);
    }
    let (mut file_a, mut file_b) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut buffer_a, mut buffer_b) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let read_a = fill(&mut file_a, &mut buffer_a)?;
        let read_b = fill(&mut file_b, &mut buffer_b)?;
        if buffer_a.get(..read_a) != buffer_b.get(..read_b) {
            return Ok(false);
        }
        if read_a == 0 {
            return Ok(true);
        }
    }
}

/// Read until `buffer` is full or the file ends. The number of bytes.
fn fill(file: &mut fs::File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while let Some(rest) = buffer.get_mut(filled..).filter(|rest| !rest.is_empty()) {
        match file.read(rest)? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}
