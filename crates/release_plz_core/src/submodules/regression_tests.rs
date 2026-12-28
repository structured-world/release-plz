use super::{SubmoduleCheckout, declared_with_config, redact};
use crate::fs_utils::Utf8TempDir;
use cargo_metadata::camino::Utf8Path;
use git_cmd::Repo;

fn check_out(release: &Utf8Path, current: &Utf8Path) -> anyhow::Result<()> {
    super::check_out(release, current, SubmoduleCheckout::default())
}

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
fn branch_conditional_denial_survives_a_detached_release() {
    // The operator's include applies to the invoking branch, not the release commit.
    let dir = Utf8TempDir::new().unwrap();
    let (release, current, _) = checkout_pair(&dir, "dep", "file:///missing/dep");
    let policy = current.directory().join("transport.config");
    fs_err::write(&policy, "[protocol \"file\"]\nallow = never\n").unwrap();
    current
        .git(&[
            "config",
            &format!("includeIf.onbranch:{}.path", current.original_branch()),
            policy.as_str(),
        ])
        .unwrap();
    assert_eq!(
        current
            .git(&["config", "--get", "protocol.file.allow"])
            .unwrap(),
        "never"
    );
    release.git(&["checkout", "--detach", "HEAD"]).unwrap();
    let err = check_out(release.directory(), current.directory()).unwrap_err();
    assert!(
        format!("{err:#}").contains("transport 'file' not allowed"),
        "{err:#}"
    );
}

#[test]
fn invoking_checkout_rewrite_is_withheld_on_failure() {
    // The mirror is configured only at the source. Its private path must
    // stay out of errors from the temporary worktree.
    let dir = Utf8TempDir::new().unwrap();
    let recorded = "file:///missing/recorded";
    let (release, current, dep) = checkout_pair(&dir, "dep", recorded);
    release.git(&["commit", "-m", "release only"]).unwrap();
    let target = release.current_commit_hash().unwrap();
    assert!(dep.git(&["cat-file", "-e", &target]).is_err());
    record_link(&release, "dep", recorded, &target);
    current
        .git(&["config", "protocol.file.allow", "always"])
        .unwrap();
    current
        .git(&[
            "config",
            "url.file:///missing/PATHSECRET.insteadOf",
            recorded,
        ])
        .unwrap();
    let err = check_out(release.directory(), current.directory()).unwrap_err();
    let message = format!("{err:#}");
    assert!(message.contains("<submodule URL>"), "{message}");
    assert!(!message.contains("PATHSECRET"), "{message}");
}

#[test]
fn nested_fetch_inherits_root_transport_restrictions() {
    // File access is explicitly allowed, but a missing child commit must
    // not cause a network retry over a forbidden transport.
    for key in ["protocol.allow", "protocol.git.allow"] {
        let dir = Utf8TempDir::new().unwrap();
        let url = "file:///missing/dep";
        let (release, current, parent) = checkout_pair(&dir, "dep", url);
        current.git(&["config", key, "never"]).unwrap();
        current
            .git(&["config", "protocol.file.allow", "always"])
            .unwrap();
        let child = parent.directory().join("dep");
        fs_err::create_dir(&child).unwrap();
        Repo::init(&child);
        parent
            .git(&["commit", "--allow-empty", "-m", "missing from child"])
            .unwrap();
        record_link(
            &parent,
            "nested",
            "git://127.0.0.1:0/nested",
            &parent.current_commit_hash().unwrap(),
        );
        parent.git(&["commit", "-m", "add child"]).unwrap();
        record_link(&release, "dep", url, &parent.current_commit_hash().unwrap());
        let err = check_out(release.directory(), current.directory()).unwrap_err();
        assert!(
            format!("{err:#}").contains("transport 'git' not allowed"),
            "{err:#}"
        );
    }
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
fn nested_local_checkout_respects_inherited_denial() {
    // The parent has already been fetched over an allowed transport. Its
    // initialized child must still respect the root's ban on local clones.
    let dir = Utf8TempDir::new().unwrap();
    let (release, current, _) = checkout_pair(&dir, "inner", "file:///missing/inner");
    let error = super::check_out_level(
        release.directory(),
        super::Counterpart::Related(current.directory()),
        Some("https://example.com/parent"),
        &super::TransportPolicy {
            protocols: [("protocol.file.allow".into(), "never".into())].into(),
            rewrites: Vec::new(),
        },
        SubmoduleCheckout::Initialized,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("transport 'file' not allowed"),
        "{error:#}"
    );
    assert!(!dir.path().join("dep/.git").exists());
}

#[test]
fn nested_urls_inherit_the_superprojects_file_permission() {
    // Both modules disappeared from the working copy. Only the release knows their URLs.
    let dir = Utf8TempDir::new().unwrap();
    let release = Repo::init(dir.path());
    let current = Utf8TempDir::new().unwrap();
    Repo::init(current.path());
    let parent = Utf8TempDir::new().unwrap();
    let dep = Repo::init(parent.path());
    let inner = Utf8TempDir::new().unwrap();
    let child = Repo::init(inner.path());
    let target = child.current_commit_hash().unwrap();
    let inner_url = url::Url::from_directory_path(inner.path()).unwrap();
    record_link(&dep, "inner", inner_url.as_str(), &target);
    dep.git(&["commit", "-m", "add inner"]).unwrap();
    let parent_url = url::Url::from_directory_path(parent.path()).unwrap();
    record_link(
        &release,
        "dep",
        parent_url.as_str(),
        &dep.current_commit_hash().unwrap(),
    );
    release
        .git(&["config", "protocol.file.allow", "always"])
        .unwrap();

    check_out(dir.path(), current.path()).unwrap();
    let nested = dir.path().join("dep/dep");
    assert!(nested.join(".git").exists());
    assert_eq!(
        git_cmd::git_in_dir(&nested, &["rev-parse", "HEAD"]).unwrap(),
        target
    );
}

#[test]
fn a_mirror_does_not_redirect_a_removed_nested_module() {
    // The mirror and the release share history, but only the original has a sibling inner.
    let sources = Utf8TempDir::new().unwrap();
    let inner = sources.path().join("inner");
    fs_err::create_dir(&inner).unwrap();
    let target = Repo::init(&inner).current_commit_hash().unwrap();
    let url = url::Url::from_directory_path(sources.path().join("parent")).unwrap();
    let dir = Utf8TempDir::new().unwrap();
    let (release, current, dep) = checkout_pair(&dir, "dep", url.as_str());
    record_link(&dep, "inner", "../inner", &target);
    dep.git(&["commit", "-m", "add inner"]).unwrap();
    record_link(
        &release,
        "dep",
        url.as_str(),
        &dep.current_commit_hash().unwrap(),
    );
    dep.git(&["rm", "--cached", "dep", ".gitmodules"]).unwrap();
    fs_err::remove_file(dep.directory().join(".gitmodules")).unwrap();
    dep.git(&["commit", "-m", "remove inner"]).unwrap();
    let mirror = url::Url::from_directory_path(dir.path().join("mirrors/parent")).unwrap();
    dep.git(&["remote", "add", "origin", mirror.as_str()])
        .unwrap();
    current
        .git(&["config", "submodule.dep.url", mirror.as_str()])
        .unwrap();
    release
        .git(&["config", "protocol.file.allow", "always"])
        .unwrap();

    check_out(dir.path(), current.directory()).unwrap();
    let nested = dir.path().join("dep/dep");
    assert!(nested.join(".git").exists());
    assert_eq!(
        git_cmd::git_in_dir(&nested, &["rev-parse", "HEAD"]).unwrap(),
        target
    );
}

#[test]
fn a_failed_optional_parent_preserves_the_required_childs_repository() {
    // The paths are siblings, but the section names overlap under Git's modules directory.
    assert_required_repository_survives("group/child", "group");
}

#[test]
fn an_optional_child_cannot_remove_the_required_parents_objects() {
    // The failed clone targets the object store of a successful checkout.
    assert_required_repository_survives("needed", "needed/objects");
}

fn assert_required_repository_survives(required: &str, optional: &str) {
    let dir = Utf8TempDir::new().unwrap();
    let (release, current, dep) = checkout_pair(&dir, required, "file:///missing/dep");
    let commit = dep.current_commit_hash().unwrap();
    release
        .git(&[
            "config",
            "-f",
            ".gitmodules",
            &format!("submodule.{optional}.path"),
            "other",
        ])
        .unwrap();
    let missing = url::Url::from_directory_path(dir.path().join("missing")).unwrap();
    release
        .git(&[
            "config",
            "-f",
            ".gitmodules",
            &format!("submodule.{optional}.url"),
            missing.as_str(),
        ])
        .unwrap();
    release.git(&["add", ".gitmodules"]).unwrap();
    release
        .git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &commit,
            "other",
        ])
        .unwrap();

    check_out(release.directory(), current.directory()).unwrap();
    assert_eq!(
        git_cmd::git_in_dir(
            &dir.path().join("dep"),
            &["rev-parse", "--verify", "HEAD^{commit}"],
        )
        .unwrap(),
        commit
    );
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
fn redirect_targets_are_withheld_on_submodule_failure() {
    // Git can report the same redirect in both a warning and a fatal error.
    let original = "https://host/project";
    for target in [
        "https://other.example/private-token/repo",
        "https://host/project/private-token/repo",
    ] {
        let message =
            format!("warning: redirecting to {target}/\nfatal: unable to access '{target}/': 403");
        let result = redact(&message, &[original]);
        assert!(!result.contains("private-token"), "{result}");
        assert!(!result.contains("other.example"), "{result}");
        assert!(result.contains("403"), "{result}");
    }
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
