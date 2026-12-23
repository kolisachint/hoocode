//! The session's `images/` folder: where it is, the `img-N` ids in it, checks on a source
//! file, and saving a result without overwriting anything.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use hoocode_code_media::{detect_supported_image_mime_type, FILE_TYPE_SNIFF_BYTES};

/// The largest source image a call may name.
pub const MAX_SOURCE_BYTES: u64 = 20 * 1024 * 1024;

/// The folder the session's images are saved to: `<session file without extension>/images`
/// (as the Shell job logs use `jobs`). Without a session file, a per-process folder in the
/// temp dir. The folder is not created here; see [`ensure_dir`].
pub fn images_dir(session_file: Option<&Path>) -> PathBuf {
    match session_file {
        Some(file) => file.with_extension("").join("images"),
        None => std::env::temp_dir()
            .join("hoocode-images")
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
        .map_err(|e| format!("Cannot create the images folder {}: {e}", dir.display()))
}

/// The number of an id like `img-12` (trimmed). `None` for anything else.
pub fn id_number(raw: &str) -> Option<u32> {
    let digits = raw.trim().strip_prefix("img-")?;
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
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let stem = name.split('.').next()?;
            id_number(stem)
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

/// Checks a source file: it exists, is a regular file, is at most [`MAX_SOURCE_BYTES`], and
/// is a PNG, JPEG, GIF or WebP by its first bytes. `shown` is the text the caller wrote, for
/// the messages. Returns the MIME type.
pub fn check_source_file(path: &Path, shown: &str) -> Result<&'static str, String> {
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
    if meta.len() > MAX_SOURCE_BYTES {
        return Err(format!(
            "source_image \"{shown}\" is {:.1} MB. The limit is 20 MB.",
            meta.len() as f64 / (1024.0 * 1024.0)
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

/// Saves `bytes` as `img-<n>.<ext>` in `dir` and returns the path. The bytes go to a temp file
/// first, then are linked to the final name, which fails when the name is taken. An existing
/// file is never overwritten.
pub fn save_image(
    dir: &Path,
    n: u32,
    ext: &str,
    bytes: &[u8],
    tag: &str,
) -> Result<PathBuf, String> {
    let target = dir.join(format!("{}.{ext}", format_id(n)));
    let temp = dir.join(format!(".{}.{tag}.tmp", format_id(n)));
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
    let saved = match std::fs::hard_link(&temp, &target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
            "{} exists already; it was not overwritten",
            target.display()
        )),
        // No hard links on this file system: rename, after checking the name is free.
        Err(_) if !target.exists() => std::fs::rename(&temp, &target)
            .map_err(|e| format!("cannot save {}: {e}", target.display())),
        Err(e) => Err(format!("cannot save {}: {e}", target.display())),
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
        let first = save_image(root.path(), 1, "png", b"one", "a").expect("first save");
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        let second = save_image(root.path(), 1, "png", b"two", "b");
        assert!(second.is_err(), "the name is taken");
        assert_eq!(
            std::fs::read(&first).unwrap(),
            b"one",
            "the first file stays"
        );
        let leftovers: Vec<_> = std::fs::read_dir(root.path()).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1, "no temp file is left behind");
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
