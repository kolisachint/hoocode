//! The session's `images/` folder: where it is, the `img-N` ids in it, checks on a source
//! file, and saving a result without overwriting anything.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use hoocode_code_media::{detect_supported_image_mime_type, FILE_TYPE_SNIFF_BYTES};

/// The largest source image an `Image` call may name: any image the tool can save (a 4K PNG is
/// tens of MB) can be edited again. It is scaled down before it is sent.
pub const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// The folder the session's images are saved to: `<session file without extension>/images`
/// (as the Shell job logs use `jobs`). Without a session file, a per-process folder in the
/// temp dir. The folder is not created here; see [`ensure_dir`].
pub fn images_dir(session_file: Option<&Path>) -> PathBuf {
    media_dir(session_file, "images")
}

/// [`images_dir`] for the folder `name` (`images` or `videos`).
pub fn media_dir(session_file: Option<&Path>, name: &str) -> PathBuf {
    match session_file {
        Some(file) => file.with_extension("").join(name),
        None => std::env::temp_dir()
            .join(format!("hoocode-{name}"))
            .join(std::process::id().to_string()),
    }
}

/// Creates the folder when it is missing, private to the user (0700 on unix).
pub fn ensure_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("Cannot create the folder {}: {e}", dir.display()))
}

/// The number of an id like `img-12` (trimmed). `None` for anything else.
pub fn id_number(raw: &str) -> Option<u32> {
    number_after(raw, "img-")
}

/// The number of an id that starts with `prefix` (trimmed), such as `vid-2`.
pub fn number_after(raw: &str, prefix: &str) -> Option<u32> {
    let digits = raw.trim().strip_prefix(prefix)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|n| *n > 0)
}

/// `img-<n>`.
pub fn format_id(n: u32) -> String {
    format!("img-{n}")
}

/// The numbers of the `img-N.<ext>` files in `dir`, in no order. A missing folder has none.
pub fn ids_on_disk(dir: &Path) -> Vec<u32> {
    numbers_on_disk(dir, "img-")
}

/// The numbers of the `<prefix>N.<ext>` files in `dir`, in no order. A missing folder has none.
pub fn numbers_on_disk(dir: &Path, prefix: &str) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let stem = name.split('.').next()?;
            number_after(stem, prefix)
        })
        .collect()
}

/// The newest ids in `dir` (highest number first), at most `limit`.
pub fn newest_ids(dir: &Path, limit: usize) -> Vec<String> {
    let mut ids = ids_on_disk(dir);
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.dedup();
    ids.into_iter().take(limit).map(format_id).collect()
}

/// The file of image `n` in `dir`, whatever its extension.
pub fn find_image_file(dir: &Path, n: u32) -> Option<PathBuf> {
    let prefix = format!("{}.", format_id(n));
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .map(|entry| entry.path())
}

/// Checks a source file: it exists, is a regular file, is at most `max` bytes, and
/// is a PNG, JPEG, GIF or WebP by its first bytes. `shown` is the text the caller wrote, for
/// the messages. Returns the MIME type.
pub fn check_source_file(path: &Path, shown: &str, max: u64) -> Result<&'static str, String> {
    let meta = std::fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("source_image \"{shown}\" does not exist. Use a file path or an id like img-1.")
        } else {
            format!("source_image \"{shown}\" cannot be read: {e}.")
        }
    })?;
    if !meta.is_file() {
        return Err(format!(
            "source_image \"{shown}\" is not a file. Give the path of an image file."
        ));
    }
    if meta.len() > max {
        return Err(format!(
            "source_image \"{shown}\" is {:.1} MB. The limit is {} MB.",
            meta.len() as f64 / (1024.0 * 1024.0),
            max / (1024 * 1024)
        ));
    }
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(FILE_TYPE_SNIFF_BYTES as u64)
                .read_to_end(&mut head)
        })
        .map_err(|e| format!("source_image \"{shown}\" cannot be read: {e}."))?;
    detect_supported_image_mime_type(&head)
        .ok_or_else(|| format!("source_image \"{shown}\" is not a PNG, JPEG, GIF or WebP image."))
}

/// How many ids [`save_image_free`] tries before it gives up.
const SAVE_TRIES: u32 = 100;

/// Why [`save_image`] did not write.
#[derive(Debug, PartialEq, Eq)]
pub enum SaveError {
    /// The name is taken. Nothing was written, nothing was overwritten.
    Taken,
    /// Anything else, as the message the model reads.
    Failed(String),
}

/// Saves `bytes` as the first free `img-<n>.<ext>` from `first` up. Returns the id it took and
/// the path. A paid image is never lost to a name that is taken: the next free id is used.
pub fn save_image_free(
    dir: &Path,
    first: u32,
    ext: &str,
    bytes: &[u8],
    tag: &str,
) -> Result<(u32, PathBuf), String> {
    save_free(dir, "img-", first, ext, bytes, tag)
}

/// [`save_image_free`] for any id prefix.
pub fn save_free(
    dir: &Path,
    prefix: &str,
    first: u32,
    ext: &str,
    bytes: &[u8],
    tag: &str,
) -> Result<(u32, PathBuf), String> {
    for n in first..first.saturating_add(SAVE_TRIES) {
        match save_new(dir, &format!("{prefix}{n}"), ext, bytes, tag) {
            Ok(path) => return Ok((n, path)),
            Err(SaveError::Taken) => continue,
            Err(SaveError::Failed(message)) => return Err(message),
        }
    }
    Err(format!("the names from {prefix}{first} on are all taken"))
}

/// Writes `bytes` to a private (0600), synced temp file in `dir`.
fn write_temp(dir: &Path, stem: &str, bytes: &[u8], tag: &str) -> Result<PathBuf, String> {
    let temp = dir.join(format!(".{stem}.{tag}.tmp"));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(&temp)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("cannot write {}: {e}", temp.display()));
    }
    Ok(temp)
}

/// Replaces `name` in `dir` with `bytes`, whole or not at all.
pub fn replace_file(dir: &Path, name: &str, bytes: &[u8], tag: &str) -> Result<(), String> {
    let temp = write_temp(dir, name, bytes, tag)?;
    std::fs::rename(&temp, dir.join(name)).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        format!("cannot save {name}: {e}")
    })
}

/// Saves `bytes` as `<stem>.<ext>` in `dir` and returns the path. The bytes go to a temp file
/// first, then are linked to the final name, which fails when the name is taken. An existing
/// file is never overwritten.
pub fn save_new(
    dir: &Path,
    stem: &str,
    ext: &str,
    bytes: &[u8],
    tag: &str,
) -> Result<PathBuf, SaveError> {
    let target = dir.join(format!("{stem}.{ext}"));
    let temp = write_temp(dir, stem, bytes, tag).map_err(SaveError::Failed)?;
    let saved = match std::fs::hard_link(&temp, &target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(SaveError::Taken),
        // No hard links on this file system: rename, after checking the name is free.
        Err(_) if !target.exists() => std::fs::rename(&temp, &target)
            .map_err(|e| SaveError::Failed(format!("cannot save {}: {e}", target.display()))),
        Err(_) => Err(SaveError::Taken),
    };
    let _ = std::fs::remove_file(&temp);
    saved.map(|()| target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_parse_only_img_numbers() {
        assert_eq!(id_number("img-2"), Some(2));
        assert_eq!(id_number(" img-12 "), Some(12));
        assert_eq!(id_number("img-0"), None);
        assert_eq!(id_number("img-"), None);
        assert_eq!(id_number("img-2x"), None);
        assert_eq!(id_number("photo.png"), None);
    }

    #[test]
    fn images_dir_sits_beside_the_session_file() {
        let dir = images_dir(Some(Path::new("/s/abc.jsonl")));
        assert_eq!(dir, PathBuf::from("/s/abc/images"));
        assert!(images_dir(None).ends_with(std::process::id().to_string()));
    }

    #[test]
    fn save_never_overwrites() {
        let root = tempfile::tempdir().expect("temp dir");
        ensure_dir(root.path()).expect("dir");
        let first = save_new(root.path(), "img-1", "png", b"one", "a").expect("first save");
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        let second = save_new(root.path(), "img-1", "png", b"two", "b");
        assert_eq!(second, Err(SaveError::Taken), "the name is taken");
        assert_eq!(
            std::fs::read(&first).unwrap(),
            b"one",
            "the first file stays"
        );
        let leftovers: Vec<_> = std::fs::read_dir(root.path()).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1, "no temp file is left behind");
    }

    #[test]
    fn a_taken_name_takes_the_next_free_id() {
        let root = tempfile::tempdir().expect("temp dir");
        ensure_dir(root.path()).expect("dir");
        std::fs::write(root.path().join("img-2.png"), b"theirs").unwrap();
        let (n, path) = save_image_free(root.path(), 2, "png", b"ours", "a").expect("saved");
        assert_eq!(n, 3);
        assert_eq!(path.file_name().unwrap(), "img-3.png");
        assert_eq!(
            std::fs::read(root.path().join("img-2.png")).unwrap(),
            b"theirs"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"ours");
    }

    #[test]
    fn newest_ids_are_sorted_and_capped() {
        let root = tempfile::tempdir().expect("temp dir");
        for n in [1, 3, 10, 2] {
            std::fs::write(root.path().join(format!("img-{n}.png")), b"x").unwrap();
        }
        assert_eq!(newest_ids(root.path(), 2), vec!["img-10", "img-3"]);
        assert_eq!(
            find_image_file(root.path(), 3)
                .unwrap()
                .file_name()
                .unwrap(),
            "img-3.png"
        );
    }
}
