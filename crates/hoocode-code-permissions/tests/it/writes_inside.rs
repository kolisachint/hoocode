//! `writes_inside`: the app-server's `workspace-write` sandbox keeps file tools in the cwd.

use hoocode_code_permissions::writes_inside;

#[test]
fn paths_in_the_cwd_are_inside_and_others_are_not() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join("src")).unwrap();
    assert!(writes_inside(&cwd, "src/main.rs"));
    assert!(writes_inside(&cwd, "new/dir/file.txt"));
    assert!(writes_inside(&cwd, &cwd.join("a.txt").to_string_lossy()));
    assert!(!writes_inside(&cwd, "../outside.txt"));
    assert!(!writes_inside(&cwd, "src/../../outside.txt"));
    assert!(!writes_inside(&cwd, "/etc/passwd"));
    assert!(!writes_inside(&cwd, ""));
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_cwd_is_not_inside() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    let other = temp.path().join("other");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::os::unix::fs::symlink(&other, cwd.join("link")).unwrap();
    assert!(!writes_inside(&cwd, "link/x.txt"));
}
