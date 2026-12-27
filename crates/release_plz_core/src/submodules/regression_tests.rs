use super::{check_out, declared_with_config, redact};
use crate::fs_utils::Utf8TempDir;

#[test]
fn skips_invalid_gitmodules_when_reconstructing_a_release_without_gitlinks() {
    // Test checkout separately because Cargo also validates Git syntax when packaging.
    let release = Utf8TempDir::new().unwrap();
    let current = Utf8TempDir::new().unwrap();
    let repo = git_cmd::Repo::init(release.path());
    let working_copy = git_cmd::Repo::init(current.path());
    fs_err::write(repo.directory().join(".gitmodules"), "[invalid\n").unwrap();
    check_out(repo.directory(), working_copy.directory()).unwrap();
}

#[test]
fn ignores_invalid_gitmodules_in_a_working_copy_without_gitlinks() {
    // The working copy can have stale metadata after removing a submodule.
    let dir = Utf8TempDir::new().unwrap();
    let repo = git_cmd::Repo::init(dir.path());
    fs_err::write(repo.directory().join(".gitmodules"), "[invalid\n").unwrap();
    assert!(declared_with_config(repo.directory()).unwrap().is_empty());
}

#[test]
fn rejects_invalid_gitmodules_when_the_index_has_a_gitlink() {
    // An indexed submodule still requires readable metadata.
    let dir = Utf8TempDir::new().unwrap();
    let repo = git_cmd::Repo::init(dir.path());
    let commit = repo.current_commit_hash().unwrap();
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        &commit,
        "dep",
    ])
    .unwrap();
    fs_err::write(repo.directory().join(".gitmodules"), "[invalid\n").unwrap();
    let Err(error) = declared_with_config(repo.directory()) else {
        panic!("invalid submodule metadata was ignored");
    };
    assert!(error.to_string().contains(".gitmodules failed"), "{error}");
}

#[test]
fn withholds_rewritten_urls_that_extend_the_original() {
    // Replacing the original first would leave the private path in Git's error.
    let original = "https://host/project";
    for rewritten in [
        "https://host/project/private-path",
        "https://host/project?token=private",
    ] {
        let message = format!("fatal: '{rewritten}' from '{original}'");
        assert_eq!(
            redact(&message, &[original, rewritten]),
            "fatal: '<submodule URL>' from '<submodule URL>'"
        );
    }
}

#[test]
fn compares_lengths_after_stripping_userinfo() {
    // Git can omit userinfo even when it makes the original URL the longest.
    let original = "https://user:long-password@host/project";
    let rewritten = "https://host/project/private-path";
    assert_eq!(redact(rewritten, &[original, rewritten]), "<submodule URL>");
}
