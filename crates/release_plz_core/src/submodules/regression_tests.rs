use super::{check_out, declared_with_config, redact};
use crate::fs_utils::Utf8TempDir;
use git_cmd::Repo;

fn record_link(repo: &Repo, name: &str, url: &str, commit: &str) {
    fs_err::write(
        repo.directory().join(".gitmodules"),
        format!("[submodule \"{name}\"]\npath = dep\nurl = {url}\n"),
    )
    .unwrap();
    repo.git(&["add", ".gitmodules"]).unwrap();
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        commit,
        "dep",
    ])
    .unwrap();
}

fn checkout_pair(dir: &Utf8TempDir, name: &str, url: &str) -> (Repo, Repo, Repo) {
    let release = Repo::init(dir.path());
    fs_err::create_dir_all(dir.path().join("current/dep")).unwrap();
    let current = Repo::init(dir.path().join("current"));
    let dep = Repo::init(current.directory().join("dep"));
    let commit = dep.current_commit_hash().unwrap();
    record_link(&release, name, url, &commit);
    record_link(&current, name, url, &commit);
    (release, current, dep)
}

#[test]
fn local_commit_precedes_an_unresolvable_tracked_url() {
    // A changed remote layout cannot invalidate an available local commit.
    let dir = Utf8TempDir::new().unwrap();
    let (release, current, dep) = checkout_pair(&dir, "dep", &"../".repeat(64));
    check_out(release.directory(), current.directory()).unwrap();
    let restored = git_cmd::git_in_dir(&dir.path().join("dep"), &["rev-parse", "HEAD"]).unwrap();
    assert_eq!(restored, dep.current_commit_hash().unwrap());
}

#[test]
fn configured_source_precedes_an_unresolvable_tracked_url() {
    // The local clone lacks the recorded commit, but the configured remote has it.
    let dir = Utf8TempDir::new().unwrap();
    let url = "../".repeat(64);
    let (release, current, _) = checkout_pair(&dir, "dep", &url);
    let source = Utf8TempDir::new().unwrap();
    let remote = Repo::init(source.path());
    remote
        .git(&["commit", "--allow-empty", "-m", "remote only"])
        .unwrap();
    let target = remote.current_commit_hash().unwrap();
    record_link(&release, "dep", &url, &target);
    current
        .git(&["config", "submodule.dep.url", source.path().as_str()])
        .unwrap();
    release
        .git(&["config", "protocol.file.allow", "always"])
        .unwrap();
    check_out(release.directory(), current.directory()).unwrap();
    let restored = git_cmd::git_in_dir(&dir.path().join("dep"), &["rev-parse", "HEAD"]).unwrap();
    assert_eq!(restored, target);
}

#[test]
fn missing_required_commit_reports_all_sources() {
    // An unusable final URL must not turn a required checkout into an optional one.
    let dir = Utf8TempDir::new().unwrap();
    let url = "../".repeat(64);
    let (release, current, _) = checkout_pair(&dir, "dep", &url);
    release
        .git(&["commit", "-m", "absent from submodule"])
        .unwrap();
    record_link(
        &release,
        "dep",
        &url,
        &release.current_commit_hash().unwrap(),
    );
    let err = check_out(release.directory(), current.directory()).unwrap_err();
    let message = format!("{err:#}");
    assert!(message.contains("from the working copy"), "{message}");
    assert!(message.contains("cannot strip one component"), "{message}");
}

#[test]
fn an_explicit_file_denial_applies_to_the_local_copy() {
    // The local optimization must respect both ways to deny file transport.
    for key in ["protocol.file.allow", "protocol.allow"] {
        let dir = Utf8TempDir::new().unwrap();
        let (release, current, _) = checkout_pair(&dir, "dep", "file:///missing/dep");
        release.git(&["config", key, "never"]).unwrap();
        let err = check_out(release.directory(), current.directory()).unwrap_err();
        assert!(
            format!("{err:#}").contains("transport 'file' not allowed"),
            "{err:#}"
        );
    }
}

#[test]
fn skipped_checkout_does_not_count_as_success() {
    // A dot name can make Git exit successfully without creating dep/.git.
    let dir = Utf8TempDir::new().unwrap();
    let (release, current, dep) = checkout_pair(&dir, ".", "file:///missing/dep");
    let sibling = dir.path().join(".git/modules/sibling");
    fs_err::create_dir_all(&sibling).unwrap();
    if check_out(release.directory(), current.directory()).is_ok() {
        assert!(dir.path().join("dep/.git").exists());
        let head = git_cmd::git_in_dir(&dir.path().join("dep"), &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(head, dep.current_commit_hash().unwrap());
    }
    assert!(sibling.exists());
}

#[test]
fn unrelated_index_paths_need_not_be_utf8() {
    // Populate the index directly since some filesystems reject these bytes.
    let dir = Utf8TempDir::new().unwrap();
    let repo = Repo::init(dir.path());
    let blob = repo.git(&["rev-parse", "HEAD:README.md"]).unwrap();
    let mut entry = format!("100644 {blob}\texcluded-").into_bytes();
    entry.extend_from_slice(b"\xff\0");
    repo.git_output_with_input(&["update-index", "-z", "--index-info"], &entry)
        .unwrap();
    fs_err::write(dir.path().join(".gitmodules"), "[invalid\n").unwrap();
    assert!(declared_with_config(dir.path()).unwrap().is_empty());
}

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
