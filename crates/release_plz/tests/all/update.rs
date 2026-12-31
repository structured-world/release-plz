use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use git_cmd::Repo;
use release_plz_core::fs_utils::Utf8TempDir;

use crate::helpers::{
    assert_cargo_semver_checks_is_installed, assert_locked_versions,
    cmd::{cargo_cmd, release_plz_cmd},
    locked_metadata,
};

/// A shared release tag predates a new, excluded test helper. Its absence
/// must not prevent the existing application from receiving its patch release.
#[test]
fn git_only_shared_tag_allows_a_new_excluded_member() {
    let (temp_dir, repo) = workspace_with_new_git_only_member("");
    let mut cmd = release_plz_cmd(&temp_dir.path().join("target"));
    cmd.current_dir(repo.directory()).arg("update");
    let output = cmd.assert().success();
    let summary = String::from_utf8_lossy(&output.get_output().stdout);
    assert_locked_versions(repo.directory(), &[("app", "1.0.1"), ("support", "1.0.1")]);
    assert!(!summary.contains("`support`"), "{summary}");
    assert!(!repo.directory().join("support/CHANGELOG.md").exists());
}

/// A newly released member also lacks a historical package despite the
/// shared tag. It joins the version group without aborting reconstruction.
#[test]
fn git_only_shared_tag_allows_a_new_released_member() {
    let (temp_dir, repo) = workspace_with_new_git_only_member(
        "\n[[package]]\nname = \"support\"\nrelease = true\nversion_group = \"product\"\n",
    );
    let mut cmd = release_plz_cmd(&temp_dir.path().join("target"));
    cmd.current_dir(repo.directory()).arg("update");
    cmd.assert().success();
    assert_locked_versions(repo.directory(), &[("app", "1.0.1"), ("support", "1.0.1")]);
    let changelog = fs_err::read_to_string(repo.directory().join("support/CHANGELOG.md")).unwrap();
    assert!(changelog.contains("## [1.0.1]"), "{changelog}");
    assert!(changelog.contains("add local support"), "{changelog}");
}

/// Only a missing member is an initial release. Invalid historical workspace
/// metadata must still abort the update rather than discard every baseline.
#[test]
fn git_only_shared_tag_rejects_an_invalid_historical_workspace() {
    let (temp_dir, repo) = workspace_with_new_git_only_member("");
    let manifest_path = repo.directory().join("Cargo.toml");
    let mut manifest: toml_edit::DocumentMut = fs_err::read_to_string(&manifest_path)
        .unwrap()
        .parse()
        .unwrap();
    manifest["workspace"]["package"]["version"] = toml_edit::value("1.0.1");
    let valid_manifest = manifest.to_string();
    manifest["workspace"]["members"]
        .as_array_mut()
        .unwrap()
        .push("missing");
    fs_err::write(&manifest_path, manifest.to_string()).unwrap();
    repo.add_all_and_commit("chore: record an invalid historical workspace")
        .unwrap();
    repo.tag_lightweight("v1.0.1").unwrap();
    fs_err::write(&manifest_path, valid_manifest).unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("fix: repair the current workspace")
        .unwrap();

    let mut cmd = release_plz_cmd(&temp_dir.path().join("target"));
    cmd.current_dir(repo.directory()).arg("update");
    let output = cmd.assert().failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr).replace('\\', "/");
    assert!(
        stderr.contains("get cargo metadata for worktree"),
        "{stderr}"
    );
    assert!(stderr.contains("missing/Cargo.toml"), "{stderr}");
}

fn workspace_with_new_git_only_member(member_config: &str) -> (Utf8TempDir, Repo) {
    let configuration = format!(
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\nrelease = false\ngit_tag_name = \"v{{{{ version }}}}\"\n\n[[package]]\nname = \"app\"\nrelease = true\nversion_group = \"product\"\n{member_config}"
    );
    let (temp_dir, repo) = init_workspace(
        &[("app", "version.workspace = true\n")],
        "\n[workspace.package]\nversion = \"1.0.0\"\n",
        &configuration,
    );
    repo.git(&["remote", "add", "origin", "https://github.com/test/project"])
        .unwrap();
    repo.tag_lightweight("v1.0.0").unwrap();

    let manifest_path = repo.directory().join("Cargo.toml");
    let mut manifest: toml_edit::DocumentMut = fs_err::read_to_string(&manifest_path)
        .unwrap()
        .parse()
        .unwrap();
    manifest["workspace"]["members"]
        .as_array_mut()
        .unwrap()
        .push("support");
    fs_err::write(&manifest_path, manifest.to_string()).unwrap();
    let support = repo.directory().join("support");
    fs_err::create_dir_all(support.join("src")).unwrap();
    fs_err::write(
        support.join("Cargo.toml"),
        "[package]\nname = \"support\"\nversion.workspace = true\nedition = \"2024\"\n",
    )
    .unwrap();
    fs_err::write(support.join("src/lib.rs"), "pub fn support() {}\n").unwrap();
    let app_manifest = repo.directory().join("app/Cargo.toml");
    let mut app: toml_edit::DocumentMut = fs_err::read_to_string(&app_manifest)
        .unwrap()
        .parse()
        .unwrap();
    app["dev-dependencies"]["support"]["path"] = toml_edit::value("../support");
    fs_err::write(app_manifest, app.to_string()).unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("fix: add local support").unwrap();
    (temp_dir, repo)
}

/// A tracked lockfile upgrade must retain its breaking-change marker even
/// when an earlier source change already keeps the package in the release.
#[test]
fn a_tracked_lockfile_upgrade_keeps_its_breaking_change_marker() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let project = temp_dir.path().join("project");
    let registry = temp_dir.path().join("registry");
    for root in [&project, &registry] {
        fs_err::create_dir_all(root.join("src")).unwrap();
        fs_err::create_dir_all(root.join("vendor/helper/src")).unwrap();
        fs_err::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2024\"\nexclude = [\"vendor\"]\n\n[workspace]\nmembers = [\".\"]\nexclude = [\"vendor/helper\"]\n\n[dependencies]\nhelper = { version = \"1\", path = \"vendor/helper\" }\n",
        )
        .unwrap();
        fs_err::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs_err::write(
            root.join("vendor/helper/Cargo.toml"),
            "[package]\nname = \"helper\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs_err::write(
            root.join("vendor/helper/src/lib.rs"),
            "pub fn helper() {}\n",
        )
        .unwrap();
        generate_lockfile(root);
    }
    fs_err::write(
        project.join("release-plz.toml"),
        "[workspace]\nsemver_check = false\n",
    )
    .unwrap();
    let repo = Repo::init(&project);
    repo.git(&["remote", "add", "origin", "https://github.com/test/project"])
        .unwrap();
    repo.tag_lightweight("app-v1.0.0").unwrap();
    fs_err::write(
        project.join("src/main.rs"),
        "fn main() { let _value = 1; }\n",
    )
    .unwrap();
    repo.add_all_and_commit("fix: update application source")
        .unwrap();
    // The vendored dependency is excluded from the root package archive, so
    // Cargo.lock is the only packaged file touched by this dependency upgrade.
    fs_err::write(
        project.join("vendor/helper/Cargo.toml"),
        "[package]\nname = \"helper\"\nversion = \"1.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    generate_lockfile(&project);
    repo.add_all_and_commit("feat!: upgrade locked helper")
        .unwrap();

    workspace_update_command(&temp_dir, &repo)
        .assert()
        .success();
    assert_locked_versions(&project, &[("app", "2.0.0"), ("helper", "1.1.0")]);
    let changelog = fs_err::read_to_string(project.join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("upgrade locked helper"), "{changelog}");
    assert!(
        changelog.contains("update application source"),
        "{changelog}"
    );
}

/// A symlinked temporary directory must not make package-file filtering
/// retain a clean merge and incorrectly apply its breaking-change marker.
#[cfg(unix)]
#[test]
fn a_symlinked_temporary_directory_does_not_release_a_clean_merge() {
    let (temp_dir, repo) = workspace_with_clean_merge(|repo| {
        // Keep Cargo's member lockfile resolvable to isolate path normalization.
        fs_err::copy(
            repo.directory().join("Cargo.lock"),
            repo.directory().join("app/Cargo.lock"),
        )
        .unwrap();
        repo.add_all_and_commit("chore: retain the package lockfile")
            .unwrap();
    });
    let alias = temp_dir.path().join("alias");
    fs_err::os::unix::fs::symlink(temp_dir.path(), &alias).unwrap();
    let mut cmd = workspace_update_command(&temp_dir, &repo);
    cmd.env("TMPDIR", &alias).env(
        "RELEASE_PLZ_LOG",
        "release_plz_core::command::update::updater=debug",
    );
    let output = cmd.assert().success();
    let summary = String::from_utf8_lossy(&output.get_output().stdout);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        summary.contains("`app`: 1.0.0 -> 1.0.1"),
        "{summary}\n{stderr}"
    );
    assert_locked_versions(repo.directory(), &[("app", "1.0.1")]);
    let changelog = fs_err::read_to_string(repo.directory().join("app/CHANGELOG.md")).unwrap();
    assert!(!changelog.contains("merge feature"), "{changelog}");
}

/// Cargo's virtual member lockfile is not an on-disk package file. Its
/// absence must not retain a clean merge with a breaking-change marker.
#[test]
fn a_generated_member_lockfile_does_not_release_a_clean_merge() {
    let (temp_dir, repo) = workspace_with_clean_merge(|_| {});
    let canonical_temp = fs_err::canonicalize(temp_dir.path()).unwrap();
    let mut cmd = workspace_update_command(&temp_dir, &repo);
    cmd.env("TMPDIR", canonical_temp).env(
        "RELEASE_PLZ_LOG",
        "release_plz_core::command::update::updater=debug",
    );
    let output = cmd.assert().success();
    let summary = String::from_utf8_lossy(&output.get_output().stdout);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        summary.contains("`app`: 1.0.0 -> 1.0.1"),
        "{summary}\n{stderr}"
    );
    assert_locked_versions(repo.directory(), &[("app", "1.0.1")]);
    let changelog = fs_err::read_to_string(repo.directory().join("app/CHANGELOG.md")).unwrap();
    assert!(!changelog.contains("merge feature"), "{changelog}");
}

fn workspace_with_clean_merge(configure: impl FnOnce(&Repo)) -> (Utf8TempDir, Repo) {
    let (temp_dir, repo) = released_workspace(
        &[("app", "version = \"1.0.0\"\n")],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    configure(&repo);
    repo.checkout_new_branch("feature").unwrap();
    change_package(&repo, "app", "fix: import a feature");
    repo.checkout_head().unwrap();
    fs_err::write(repo.directory().join("app/src/main.rs"), "fn main() {}\n").unwrap();
    repo.add_all_and_commit("fix: add a binary").unwrap();
    repo.git(&["merge", "--no-ff", "-m", "feat!: merge feature", "feature"])
        .unwrap();
    (temp_dir, repo)
}

#[test]
fn semver_check_preserves_explicit_default_target_directory() {
    for variable in ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
        let (_temp_dir, repo) = update_with_removed_function(|repo, cmd| {
            cmd.env(variable, repo.directory().join("target"));
        });

        // Even when it matches Cargo's default, an explicit target directory
        // must retain the rustdoc build artifacts for reuse on the next run.
        assert!(
            repo.directory().join("target/doc/one.json").exists(),
            "{variable}"
        );
    }
}

#[test]
fn semver_check_preserves_target_directory_from_cargo_config() {
    let (_temp_dir, repo) = update_with_removed_function(|repo, _| {
        let cargo_dir = repo.directory().join(".cargo");
        fs_err::create_dir(&cargo_dir).unwrap();
        fs_err::write(
            cargo_dir.join("config.toml"),
            "[build]\ntarget-dir = \"custom\"\n",
        )
        .unwrap();
    });

    // Unlike the target directory variables, `build.target-dir` is only visible in
    // the cargo metadata, and it must retain the rustdoc build artifacts all the same.
    assert!(repo.directory().join("custom/doc/one.json").exists());
}

#[test]
fn semver_check_builds_in_a_temporary_target_directory_by_default() {
    // Without a configured target directory, release-plz picks one per package.
    let (temp_dir, _repo) = update_with_removed_function(|_, _| {});

    // Without a temporary target directory, cargo-semver-checks would build the
    // baseline in `registry/target`, the default target directory of its workspace.
    assert!(!temp_dir.path().join("registry/target").exists());
}

/// Runs `release-plz update` with semver checks after a `fix:` commit to `one`,
/// whose published version has a public function missing from the local one.
/// The target directory variables are removed, so `configure` decides the target
/// directory. It runs before the commit, as release-plz rejects uncommitted changes.
fn update_with_removed_function(
    configure: impl FnOnce(&Repo, &mut assert_cmd::Command),
) -> (Utf8TempDir, Repo) {
    assert_cargo_semver_checks_is_installed();
    let (temp_dir, repo) = released_workspace(
        &[("one", "version = \"1.0.0\"\n")],
        "",
        "[workspace]\nsemver_check = true\n",
    );
    fs_err::write(
        temp_dir.path().join("registry/one/src/lib.rs"),
        "pub fn removed() {}\n",
    )
    .unwrap();
    let mut cmd = workspace_update_command(&temp_dir, &repo);
    cmd.env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR");
    configure(&repo, &mut cmd);
    change_package(&repo, "one", "fix: update library");

    cmd.assert().success();

    // The current and the baseline version have the same name and version, so they
    // write the same rustdoc JSON file in the shared target directory. The `fix`
    // commit bumps the major version only if the removed function is still detected.
    assert_locked_versions(repo.directory(), &[("one", "2.0.0")]);
    (temp_dir, repo)
}

#[test]
fn semver_check_uses_publish_features() {
    assert_cargo_semver_checks_is_installed();
    let removed_functions = [
        "default_feature",
        "listed_feature",
        "unlisted_feature",
        "internal_feature",
        "optional_dependency",
    ];
    for (release_plz_toml, expected_reported) in [
        // Values can hold several features, qualified with the package name. `two?/x`
        // doesn't enable the optional dependency, so `optional_dependency` stays hidden.
        (
            "publish_features = [\"one/listed two?/x\"]\n",
            &["default_feature", "listed_feature"][..],
        ),
        // Unlike `two?/x`, `two/x` enables `two`, so cargo-semver-checks must get the `two`
        // feature, as it can't enable features of dependencies. `one?/listed` enables
        // `listed`, because cargo ignores the `?` after the name of the package itself.
        (
            "publish_features = [\"two/x\", \"one?/listed\"]\n",
            &["default_feature", "listed_feature", "optional_dependency"],
        ),
        // `cargo publish --all-features` also enables the unlisted features, including
        // `_internal`, which cargo-semver-checks doesn't enable by default.
        (
            "publish_features = [\"listed\"]\n[[package]]\nname = \"one\"\npublish_all_features = true\n",
            &removed_functions,
        ),
    ] {
        let (temp_dir, repo) = released_workspace(
            &[
                (
                    "one",
                    "version = \"1.0.0\"\n\
                     [dependencies]\n\
                     two = { path = \"../two\", version = \"1.0.0\", optional = true }\n\
                     [features]\n\
                     default = [\"std\"]\n\
                     std = []\n\
                     listed = []\n\
                     unlisted = []\n\
                     _internal = []\n",
                ),
                ("two", "version = \"1.0.0\"\n[features]\nx = []\n"),
            ],
            "",
            &format!("[workspace]\nsemver_check = true\n{release_plz_toml}"),
        );
        // The published version has a function behind each kind of feature, and the
        // `fix` commit removes all of them.
        fs_err::write(
            temp_dir.path().join("registry/one/src/lib.rs"),
            "#[cfg(feature = \"std\")]\npub fn default_feature() {}\n\
             #[cfg(feature = \"listed\")]\npub fn listed_feature() {}\n\
             #[cfg(feature = \"unlisted\")]\npub fn unlisted_feature() {}\n\
             #[cfg(feature = \"_internal\")]\npub fn internal_feature() {}\n\
             #[cfg(feature = \"two\")]\npub fn optional_dependency() {}\n",
        )
        .unwrap();
        change_package(&repo, "one", "fix: remove functions");

        let output = run_workspace_update(&temp_dir, &repo, None);

        // cargo-semver-checks reports a removed function only if it enabled its feature,
        // like `cargo publish` does with the configured features.
        for function in removed_functions {
            assert_eq!(
                output.contains(&format!("function one::{function},")),
                expected_reported.contains(&function),
                "{function} with config:\n{release_plz_toml}\noutput:\n{output}"
            );
        }
    }
}

#[test]
fn semver_check_checks_each_configured_feature_set() {
    assert_cargo_semver_checks_is_installed();
    let (temp_dir, repo) = released_workspace(
        &[
            (
                "one",
                "version = \"1.0.0\"\n\
                 [features]\n\
                 default = [\"std\"]\n\
                 std = []\n\
                 serde = []\n\
                 extra = []\n",
            ),
            // Unlike `one`, `two` has no default features, and `extra` isn't in the
            // workspace set. cargo-semver-checks' heuristic would enable it, though.
            ("two", "version = \"1.0.0\"\n[features]\nextra = []\n"),
        ],
        "",
        // `two` inherits the workspace set, while `one` overrides it with its own sets.
        "[workspace]\n\
         semver_check = true\n\
         semver_check_features = [[\"default\"]]\n\
         [[package]]\n\
         name = \"one\"\n\
         publish_features = [\"extra\"]\n\
         semver_check_features = [[], [\"default\"], [\"std\", \"serde\"]]\n",
    );
    // The published version of `one` has a function behind each feature set, plus one
    // behind the publish features, and the `fix` commit removes all of them.
    fs_err::write(
        temp_dir.path().join("registry/one/src/lib.rs"),
        "#[cfg(not(feature = \"std\"))]\npub fn no_std_function() {}\n\
         #[cfg(feature = \"default\")]\npub fn default_function() {}\n\
         #[cfg(feature = \"serde\")]\npub fn serde_function() {}\n\
         #[cfg(feature = \"extra\")]\npub fn extra_function() {}\n",
    )
    .unwrap();
    // The published version of `two` has a function behind `extra`, and the `fix` commit
    // removes it.
    fs_err::write(
        temp_dir.path().join("registry/two/src/lib.rs"),
        "#[cfg(feature = \"extra\")]\npub fn extra_function() {}\n",
    )
    .unwrap();
    change_package(&repo, "one", "fix: remove functions");
    change_package(&repo, "two", "fix: remove function");

    let output = run_workspace_update(&temp_dir, &repo, None);

    // Each set of `one` reports the functions it enables, after a line with its features.
    // Three labeled reports prove that `one` checks its own sets instead of the workspace one.
    // No set enables `extra`: the sets replace the publish features.
    let reports: Vec<(&str, Vec<&str>)> = output
        .split("Features: ")
        .skip(1)
        .map(|report| {
            let functions = [
                "no_std_function",
                "default_function",
                "serde_function",
                "extra_function",
            ]
            .into_iter()
            .filter(|function| report.contains(&format!("function one::{function},")))
            .collect();
            (report.lines().next().unwrap(), functions)
        })
        .collect();
    assert_eq!(
        reports,
        [
            ("(none)", vec!["no_std_function"]),
            ("default", vec!["default_function"]),
            ("std, serde", vec!["serde_function"]),
        ],
        "{output}"
    );
    // `two` checks the workspace set, as it lacks the features of `one`'s sets. The set doesn't
    // enable `extra`, so removing `extra_function` is compatible. Without the workspace set,
    // cargo-semver-checks' heuristic would enable `extra` and report the removal.
    // Even without default features, `["default"]` is a valid set.
    assert!(
        output.contains("`two`: 1.0.0 -> 1.0.1 (✓ API compatible changes)"),
        "{output}"
    );
}

#[test]
fn update_workspace_without_publishable_packages() {
    let (temp_dir, repo) = released_workspace(
        &[("one", "version = \"1.0.0\"\npublish = false\n")],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    change_package(&repo, "one", "feat: update private package");
    let original_commit = repo.current_commit_hash().unwrap();

    run_workspace_update(&temp_dir, &repo, None);

    repo.is_clean().unwrap();
    assert_eq!(repo.current_commit_hash().unwrap(), original_commit);
    assert!(!repo.directory().join("one/CHANGELOG.md").exists());
}

#[test]
fn update_bumps_version_whose_build_metadata_changed_since_release() {
    let (temp_dir, repo) = released_workspace(
        &[("one", "version.workspace = true\n")],
        "\n[workspace.package]\nversion = \"0.2.0+sdk-1.4.363\"\n",
        "[workspace]\nsemver_check = false\n",
    );
    // Only the build metadata changes, so `0.2.0` is still the published version.
    set_workspace_version(&repo, "0.2.0+sdk-1.4.363", "0.2.0+sdk-1.4.370");
    change_package(&repo, "one", "fix: update one");

    let summary = run_workspace_update(&temp_dir, &repo, None);

    assert_locked_versions(repo.directory(), &[("one", "0.2.1+sdk-1.4.370")]);
    assert!(
        summary.contains("`one`: 0.2.0+sdk-1.4.363 -> 0.2.1+sdk-1.4.370"),
        "{summary}"
    );
    let changelog = fs_err::read_to_string(repo.directory().join("one/CHANGELOG.md")).unwrap();
    assert!(
        changelog.contains("/compare/v0.2.0+sdk-1.4.363...v0.2.1+sdk-1.4.370"),
        "{changelog}"
    );
}

#[test]
fn update_ignores_inherited_dev_dependency_requirement_changes() {
    for (kind, released) in [
        ("dev-dependencies", false),
        ("dependencies", true),
        ("build-dependencies", true),
    ] {
        let package = format!("version = \"1.0.0\"\n[{kind}]\nanyhow.workspace = true\n");
        // Patch the registry dependency `anyhow` with a local stub, so cargo resolves it offline.
        let (temp_dir, repo) = released_workspace(
            &[
                ("one", &package),
                ("anyhow", "version = \"1.0.5\"\npublish = false\n"),
            ],
            "[workspace.dependencies]\nanyhow = \"1.0.0\"\n\
             [patch.crates-io]\nanyhow = { path = \"anyhow\" }\n",
            "[workspace]\nsemver_check = false\n",
        );
        // Only the workspace manifest changes: the package has no commits of its own.
        let manifest_path = repo.directory().join("Cargo.toml");
        let manifest = fs_err::read_to_string(&manifest_path).unwrap();
        fs_err::write(
            manifest_path,
            manifest.replace("anyhow = \"1.0.0\"", "anyhow = \"1.0.1\""),
        )
        .unwrap();
        repo.add_all_and_commit("chore: update workspace dependency")
            .unwrap();

        run_workspace_update(&temp_dir, &repo, None);

        if released {
            assert_locked_versions(repo.directory(), &[("one", "1.0.1")]);
            let changelog =
                fs_err::read_to_string(repo.directory().join("one/CHANGELOG.md")).unwrap();
            assert!(
                changelog.contains("update Cargo.toml dependencies"),
                "{changelog}"
            );
        } else {
            // No version bump and no changelog: release-plz didn't touch the repository.
            repo.is_clean().unwrap();
        }
    }
}

#[test]
fn update_changelog_includes_distinct_author_and_committer() {
    for (body, expected) in [
        (
            "{{ commit.author.name }} <{{ commit.author.email }}> committed by {{ commit.committer.name }} <{{ commit.committer.email }}>",
            "Author Person <author@example.com> committed by Committer Person <committer@example.com>",
        ),
        ("{{ commit.author.email }}", "author@example.com"),
    ] {
        let config = format!(
            r#"
[workspace]
semver_check = false
[changelog]
body = """
{{% for commit in commits %}}
{body}
{{% endfor %}}
"""
"#
        );
        let (temp_dir, repo) = released_workspace(&[("one", "version = \"1.0.0\"\n")], "", &config);
        fs_err::write(repo.directory().join("one/src/lib.rs"), "// Updated\n").unwrap();
        repo.git(&["add", "."]).unwrap();
        repo.git(&[
            "-c",
            "user.name=Committer Person",
            "-c",
            "user.email=committer@example.com",
            "commit",
            "--author=Author Person <author@example.com>",
            "-m",
            "fix: update package",
        ])
        .unwrap();

        run_workspace_update(&temp_dir, &repo, None);

        let changelog = fs_err::read_to_string(repo.directory().join("one/CHANGELOG.md")).unwrap();
        assert!(changelog.contains(expected), "{changelog}");
    }
}

#[test]
fn changelog_include_uses_only_the_requested_packages_original_commits() {
    let config = r#"
[workspace]
semver_check = false
[[package]]
name = "one"
changelog_include = ["two", "two"]
[[package]]
name = "two"
changelog_include = ["three"]
"#;
    let (temp_dir, repo) = released_workspace(
        &[
            ("one", "version = \"1.0.0\"\n"),
            ("two", "version = \"1.0.0\"\n"),
            ("three", "version = \"1.0.0\"\n"),
        ],
        "",
        config,
    );
    for name in ["one", "two", "three"] {
        change_package(&repo, name, &format!("fix: update {name}"));
    }

    run_workspace_update(&temp_dir, &repo, None);

    for (name, included) in [
        ("one", vec!["one", "two"]),
        ("two", vec!["two", "three"]),
        ("three", vec!["three"]),
    ] {
        let changelog =
            fs_err::read_to_string(repo.directory().join(name).join("CHANGELOG.md")).unwrap();
        for source in ["one", "two", "three"] {
            assert_eq!(
                changelog.matches(&format!("update {source}")).count(),
                usize::from(included.contains(&source)),
                "{name}: {changelog}",
            );
        }
    }
}

#[test]
fn changelog_include_commits_bump_the_version_at_most_by_a_patch() {
    let config = r#"
[workspace]
semver_check = false
[[package]]
name = "without_commits"
changelog_include = ["core"]
[[package]]
name = "with_feature"
changelog_include = ["core"]
"#;
    let (temp_dir, repo) = released_workspace(
        &[
            ("without_commits", "version = \"1.0.0\"\n"),
            ("with_feature", "version = \"1.0.0\"\n"),
            ("core", "version = \"1.0.0\"\n"),
        ],
        "",
        config,
    );
    change_package(&repo, "core", "feat!: break core");
    change_package(&repo, "with_feature", "feat: update with_feature");

    run_workspace_update(&temp_dir, &repo, None);

    // The breaking change of `core` doesn't break the packages that include its commits.
    assert_locked_versions(
        repo.directory(),
        &[
            // Only the included commits release it, as if `core` was a dependency.
            ("without_commits", "1.0.1"),
            // Its own `feat` commit requires a bigger increment than the included commits.
            ("with_feature", "1.1.0"),
            ("core", "2.0.0"),
        ],
    );
    // The changelog lists the breaking change, even if it only bumps the patch.
    let changelog =
        fs_err::read_to_string(repo.directory().join("without_commits/CHANGELOG.md")).unwrap();
    assert!(changelog.contains("break core"), "{changelog}");
}

#[tokio::test]
async fn update_relocated_workspace_preserves_original_manifests() {
    let (temp_dir, repo) = released_workspace(
        &[
            ("support", "version = \"1.0.0\"\n"),
            (
                "consumer",
                "version = \"1.0.0\"\n[dependencies]\nsupport = { path = \"../support\", version = \"=1.0.0\" }\n",
            ),
        ],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    change_package(&repo, "support", "feat: update support");
    let metadata = locked_metadata(repo.directory());
    let copied = release_plz_core::copy_to_temp_dir(repo.directory()).unwrap();
    let copied_project = copied.path().join("project");
    let request = release_plz_core::update_request::UpdateRequest::new(metadata)
        .unwrap()
        .set_local_manifest(copied_project.join("Cargo.toml"))
        .unwrap()
        .with_registry_manifest_path(&temp_dir.path().join("registry/Cargo.toml"))
        .unwrap()
        .with_default_package_config(
            release_plz_core::UpdateConfig::default().with_semver_check(false),
        );

    release_plz_core::update(&request).await.unwrap();

    // release-pr retains the original metadata while updating the copied checkout.
    assert_locked_versions(
        &copied_project,
        &[("support", "1.1.0"), ("consumer", "1.0.1")],
    );
    repo.is_clean().unwrap();
    assert_locked_versions(
        repo.directory(),
        &[("support", "1.0.0"), ("consumer", "1.0.0")],
    );
}

#[test]
fn update_reuses_package_files_after_source_content_changes() {
    // The three historical snapshots differ only in Rust source contents. Cargo
    // is invoked once for the local history and once for the released source tree.
    assert_package_file_listings_with_change("source contents", |_| {}, 2, 2);
}

#[test]
fn update_lists_package_files_again_after_changes_beyond_source_contents() {
    // Only some cases change Cargo's file list. The others, such as the
    // lockfile, the build configuration or the workspace license, show that
    // any tree change beyond the contents of Rust sources makes Cargo list the
    // files again.
    for (path, contents) in [
        (
            "one/Cargo.toml",
            "[package]\nname = \"one\"\nversion = \"1.0.0\"\nedition = \"2024\"\ninclude = [\"src/**\"]\n",
        ),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"one\"]\nresolver = \"3\"\n[workspace.package]\nlicense = \"MIT\"\n",
        ),
        ("one/.gitignore", "ignored\n"),
        (".cargo/config.toml", "[build]\njobs = 1\n"),
        ("one/src/extra.rs", "// Another module\n"),
        (
            "one/nested/Cargo.toml",
            "[package]\nname = \"nested\"\nversion = \"0.1.0\"\n[workspace]\n",
        ),
        (
            "Cargo.lock",
            "# Changed lockfile\nversion = 4\n[[package]]\nname = \"one\"\nversion = \"1.0.0\"\n",
        ),
    ] {
        // HEAD and its parent must each ask Cargo. The parent and initial
        // release differ only in Rust contents and share the second list.
        assert_package_file_listings_with_change(
            path,
            |repo| {
                let changed = repo.directory().join(path);
                fs_err::create_dir_all(changed.parent().unwrap()).unwrap();
                fs_err::write(changed, contents).unwrap();
            },
            3,
            1,
        );
    }
}

#[cfg(unix)]
#[test]
fn update_lists_package_files_again_after_mode_changes() {
    // Executable scripts can be Cargo or rustc wrappers. As for other changes
    // beyond source contents, HEAD and its parent must each ask Cargo.
    assert_package_file_listings_with_change(
        "executable source",
        |repo| crate::helpers::make_executable(&repo.directory().join("one/src/lib.rs")),
        3,
        1,
    );
}

#[test]
fn update_lists_package_files_again_after_changes_in_skipped_commits() {
    // Both fixes change only Rust sources, but the path-limited walk skips the
    // build configuration commit between them, so the first fix differs from
    // HEAD, the previous checkout, beyond source contents. HEAD and the first
    // fix each ask Cargo, and the release snapshot reuses the second list.
    assert_package_file_listings_with_change(
        "skipped commits",
        |repo| {
            let config = repo.directory().join(".cargo/config.toml");
            fs_err::create_dir_all(config.parent().unwrap()).unwrap();
            fs_err::write(config, "[build]\njobs = 1\n").unwrap();
            repo.add_all_and_commit("chore: build config").unwrap();
        },
        3,
        1,
    );
}

#[test]
fn update_lists_package_files_again_after_changes_beyond_the_first_batch() {
    // The walk has more snapshots than the first `diff-tree` batch compares,
    // and a commit in a later batch adds a Rust source. HEAD and the parent of
    // that commit each ask Cargo, and every other snapshot reuses a list.
    assert_package_file_listings_with_change(
        "later batch",
        |repo| {
            for i in 0..20 {
                if i == 10 {
                    fs_err::write(repo.directory().join("one/src/extra.rs"), "").unwrap();
                }
                change_package(repo, "one", &format!("fix: change {i}"));
            }
        },
        3,
        21,
    );
}

#[cfg(unix)]
#[test]
fn update_lists_package_files_when_checkout_hooks_change_files() {
    for (event, configured) in [
        ("post-checkout", false),
        ("post-index-change", false),
        ("reference-transaction", false),
        ("post-checkout", true),
    ] {
        let case = format!("{event}, configured={configured}");
        let (temp_dir, repo) = single_package_workspace();
        change_package(&repo, "one", "fix: first change");
        change_package(&repo, "one", "fix: second change");
        // Some checkout hooks also run when committing, so install the hook
        // after the setup commits.
        if configured {
            // Git 2.54 and later also run hooks defined in the configuration.
            // Older Git ignores them, but they still disable reuse.
            let script = ".git/generate-package-file";
            install_checkout_hook(&repo.directory().join(script));
            repo.git(&["config", "hook.generate.event", event]).unwrap();
            repo.git(&["config", "hook.generate.command", script])
                .unwrap();
        } else {
            install_checkout_hook(&repo.directory().join(".git/hooks").join(event));
        }

        // The hook removes the generated file at the released snapshot. A list
        // reused from its successor would hide the equal released snapshot and
        // bring the initial commit into the changelog.
        assert_package_file_listings(&temp_dir, &repo, &case, 4, 0);
    }
}

#[cfg(unix)]
#[test]
fn update_lists_package_files_when_older_snapshots_track_a_checkout_hook() {
    let (temp_dir, repo) = single_package_workspace();
    repo.git(&["config", "core.hooksPath", ".hooks"]).unwrap();
    let hook = repo.directory().join(".hooks/post-checkout");
    install_checkout_hook(&hook);
    repo.git(&["add", "."]).unwrap();
    repo.git(&["commit", "--amend", "--no-edit"]).unwrap();
    change_package(&repo, "one", "fix: first change");
    // The hook is absent at HEAD but runs at older snapshots. Checking for it
    // only when the walk starts would still reuse a stale list.
    fs_err::remove_file(&hook).unwrap();
    change_package(&repo, "one", "fix: second change");
    // Neither HEAD nor the second change has the hook, so the second change
    // reuses HEAD's list. The hook's removal makes the first change ask Cargo,
    // and the release snapshot must check for the hook again rather than keep
    // the answer for the newer checkouts.
    change_package(&repo, "one", "fix: third change");

    assert_package_file_listings(&temp_dir, &repo, "tracked hook", 4, 1);
}

/// Install at `hook` an executable script that removes the untracked file
/// `one/generated.txt` when `one/src/lib.rs` still has the contents written by
/// [`init_workspace`], and creates it otherwise.
#[cfg(unix)]
fn install_checkout_hook(hook: &Utf8Path) {
    fs_err::create_dir_all(hook.parent().unwrap()).unwrap();
    fs_err::write(
        hook,
        "#!/bin/sh\n\
         if grep -q 'Initial release' one/src/lib.rs; then\n\
             rm -f one/generated.txt\n\
         else\n\
             echo 'generated data' > one/generated.txt\n\
         fi\n",
    )
    .unwrap();
    crate::helpers::make_executable(hook);
}

#[cfg(unix)]
#[test]
fn update_lists_package_files_with_a_symlinked_manifest() {
    let (temp_dir, repo) = init_workspace(
        &[("one", "version = \"1.0.0\"\ninclude = [\"src/**\"]\n")],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    for dir in [
        repo.directory().to_path_buf(),
        temp_dir.path().join("registry"),
    ] {
        fs_err::write(dir.join("one/src/extra.rs"), "// Initial extra module\n").unwrap();
    }
    let package = repo.directory().join("one");
    let manifest = package.join("manifest.rs");
    fs_err::rename(package.join("Cargo.toml"), &manifest).unwrap();
    std::os::unix::fs::symlink("manifest.rs", package.join("Cargo.toml")).unwrap();
    repo.git(&["add", "."]).unwrap();
    repo.git(&["commit", "--amend", "-m", "feat!: initial API"])
        .unwrap();

    fs_err::write(package.join("src/extra.rs"), "// Extra capability\n").unwrap();
    repo.add_all_and_commit("feat: extra capability").unwrap();
    let contents = fs_err::read_to_string(&manifest).unwrap();
    fs_err::write(&manifest, contents.replace("src/**", "src/lib.rs")).unwrap();
    change_package(&repo, "one", "fix: select sources");

    let logs = run_workspace_update_with_logs(&temp_dir, &repo);

    // The symlink itself is unchanged, but its regular .rs target changes
    // Cargo's file selection. Reusing HEAD's list also hides the equal released
    // snapshot, bringing the already released breaking change into this update.
    assert_locked_versions(repo.directory(), &[("one", "1.1.0")]);
    let changelog = fs_err::read_to_string(package.join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("extra capability"), "{changelog}");
    assert!(changelog.contains("select sources"), "{changelog}");
    assert!(!changelog.contains("initial API"), "{changelog}");
    assert!(
        !logs.contains("reusing historical package file list"),
        "{logs}"
    );
}

#[cfg(unix)]
#[test]
fn update_restores_the_lockfile_rewritten_by_cargo_before_1_87() {
    let (temp_dir, repo) = single_package_workspace();
    change_package(&repo, "one", "fix: first change");
    // Cargo rewrites this hand-written lockfile when it resolves the workspace to
    // package a lockfile. Left rewritten, it would stop the walk from checking
    // out the first change, which has another lockfile.
    fs_err::write(
        repo.directory().join("Cargo.lock"),
        "# Hand-written lockfile\nversion = 3\n[[package]]\nname = \"one\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    change_package(&repo, "one", "fix: second change");
    // Emulate a Cargo that predates `--exclude-lockfile` and rejects it.
    let old_cargo = temp_dir.path().join("old-cargo");
    fs_err::write(
        &old_cargo,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = --exclude-lockfile ]; then
        echo "error: unexpected argument '--exclude-lockfile' found" >&2
        exit 1
    fi
done
exec "$REAL_CARGO" "$@"
"#,
    )
    .unwrap();
    crate::helpers::make_executable(&old_cargo);

    let output = workspace_update_command(&temp_dir, &repo)
        .env("CARGO", &old_cargo)
        .env("REAL_CARGO", env!("CARGO"))
        .env("RELEASE_PLZ_LOG", "release_plz_core=debug")
        .assert()
        .success();

    // Each listing falls back to packaging the lockfile.
    let logs = String::from_utf8(output.get_output().stderr.clone()).unwrap();
    assert!(
        logs.contains("Run `cargo package --list --quiet --allow-dirty` in"),
        "{logs}"
    );
    assert_patch_release(&repo, "old cargo", &["first change", "second change"]);
}

/// Run [`assert_package_file_listings`] on a [`single_package_workspace`]
/// after the commits `fix: first change` and `fix: second change` to the Rust
/// source of `one`. `change` runs before the second source change is committed.
/// Changes it leaves uncommitted are committed with that source change, so they
/// land in a walked commit, while a change it commits on its own outside the
/// package directory is skipped by the path-limited walk.
fn assert_package_file_listings_with_change(
    case: &str,
    change: impl FnOnce(&Repo),
    cargo_runs: usize,
    reuses: usize,
) {
    let (temp_dir, repo) = single_package_workspace();
    change_package(&repo, "one", "fix: first change");
    change(&repo);
    change_package(&repo, "one", "fix: second change");
    assert_package_file_listings(&temp_dir, &repo, case, cargo_runs, reuses);
}

/// Assert that updating the [`single_package_workspace`] of `repo` runs
/// `cargo package --list` `cargo_runs` times, including once for the released
/// source tree, and reuses a historical package file list `reuses` times, while
/// the update still finds the package changes `fix: first change` and
/// `fix: second change` but not the initial commit.
fn assert_package_file_listings(
    temp_dir: &Utf8TempDir,
    repo: &Repo,
    case: &str,
    cargo_runs: usize,
    reuses: usize,
) {
    let logs = run_workspace_update_with_logs(temp_dir, repo);

    assert_eq!(
        logs.matches("Run `cargo package --list").count(),
        cargo_runs,
        "{case}: {logs}"
    );
    assert_eq!(
        logs.matches("reusing historical package file list").count(),
        reuses,
        "{case}: {logs}"
    );
    assert_patch_release(repo, case, &["first change", "second change"]);
}

/// Creates a workspace with [`init_workspace`] whose only package `one` is at 1.0.0.
fn single_package_workspace() -> (Utf8TempDir, Repo) {
    let (temp_dir, repo) = init_workspace(
        &[("one", "version = \"1.0.0\"\n")],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    // Converted line endings would make every snapshot differ from the release.
    repo.git(&["config", "core.autocrlf", "false"]).unwrap();
    // Ignore a global hooks path: its hooks would disable package file list
    // reuse, and it would hide the hooks that tests install in .git/hooks.
    repo.git(&["config", "core.hooksPath", ".git/hooks"])
        .unwrap();
    (temp_dir, repo)
}

/// Assert that the update released `one` as 1.0.1 with a changelog that lists
/// `messages` but not the initial commit, "add README".
fn assert_patch_release(repo: &Repo, case: &str, messages: &[&str]) {
    assert_locked_versions(repo.directory(), &[("one", "1.0.1")]);
    let changelog = fs_err::read_to_string(repo.directory().join("one/CHANGELOG.md")).unwrap();
    for message in messages {
        assert!(changelog.contains(message), "{case}: {changelog}");
    }
    assert!(!changelog.contains("add README"), "{case}: {changelog}");
}

#[test]
fn update_lists_package_files_of_replaced_commits() {
    let (temp_dir, repo) = single_package_workspace();
    let release = repo.current_commit_hash().unwrap();
    repo.git(&["commit", "--allow-empty", "-m", "fix: add extra"])
        .unwrap();
    let replaced = repo.current_commit_hash().unwrap();
    change_package(&repo, "one", "fix: second change");
    // Checkouts of the empty commit follow its replacement, which adds a
    // packaged file. The empty commit's own tree differs from HEAD's only in a
    // Rust source.
    repo.git(&["checkout", "--detach", &release]).unwrap();
    fs_err::write(repo.directory().join("one/extra.txt"), "extra\n").unwrap();
    repo.add_all_and_commit("fix: add extra").unwrap();
    let replacement = repo.current_commit_hash().unwrap();
    repo.git(&["checkout", "-"]).unwrap();
    repo.git(&["replace", &replaced, &replacement]).unwrap();

    let logs = run_workspace_update_with_logs(&temp_dir, &repo);

    // Reusing HEAD's file list would miss the added file and make the replaced
    // commit equal the release, stopping the walk there.
    assert!(
        !logs.contains("reusing historical package file list"),
        "{logs}"
    );
    assert_patch_release(&repo, "replaced commits", &["add extra", "second change"]);
}

#[test]
fn update_refreshes_package_files_for_each_historical_snapshot() {
    let (temp_dir, repo) = init_workspace(
        &[("one", "version = \"1.0.0\"\n")],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    let package = repo.directory().join("one");
    fs_err::write(package.join("src/old.rs"), "pub fn added() {}\n").unwrap();
    repo.add_all_and_commit("feat: add module").unwrap();
    fs_err::rename(package.join("src/old.rs"), package.join("src/new.rs")).unwrap();
    repo.add_all_and_commit("fix: rename module").unwrap();

    run_workspace_update(&temp_dir, &repo, None);

    assert_locked_versions(repo.directory(), &[("one", "1.1.0")]);
    let changelog = fs_err::read_to_string(package.join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("add module"), "{changelog}");
    assert!(changelog.contains("rename module"), "{changelog}");
    // There is no release tag: the initial snapshot bounds the walk by package
    // equality. Reusing HEAD's file list would miss that boundary and include
    // the initial commit, whose message Repo::init sets to "add README".
    assert!(!changelog.contains("add README"), "{changelog}");
}

#[test]
fn update_detects_readme_changes_outside_the_package() {
    let (temp_dir, repo) = init_workspace(
        &[("one", "version = \"1.0.0\"\nreadme = \"../README.md\"\n")],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    fs_err::copy(
        repo.directory().join("README.md"),
        temp_dir.path().join("registry/README.md"),
    )
    .unwrap();
    run_workspace_update(&temp_dir, &repo, None);
    repo.is_clean().unwrap();

    // Cargo lists the external README under a generated package-relative name.
    // Package contents can compare equal, so the separate README check matters.
    fs_err::write(
        repo.directory().join("README.md"),
        "# Updated documentation\n",
    )
    .unwrap();
    repo.add_all_and_commit("fix: improve documentation")
        .unwrap();

    run_workspace_update(&temp_dir, &repo, None);

    assert_locked_versions(repo.directory(), &[("one", "1.0.1")]);
    let changelog = fs_err::read_to_string(repo.directory().join("one/CHANGELOG.md")).unwrap();
    assert!(changelog.contains("improve documentation"), "{changelog}");
    assert!(!changelog.contains("add README"), "{changelog}");
}

#[test]
fn update_workspace_with_detached_head() {
    update_detached_workspace(None);
}

#[test]
fn update_workspace_with_detached_head_and_explicit_repo_url() {
    update_detached_workspace(Some("https://github.com/test/explicit"));
}

fn update_detached_workspace(repo_url: Option<&str>) {
    let (temp_dir, repo) = init_workspace(
        &[
            ("one", "version = \"0.1.0\"\n"),
            ("two", "version = \"0.1.0\"\n"),
        ],
        "",
        "[workspace]\nsemver_check = false\n",
    );
    if repo_url.is_none() {
        repo.git(&["remote", "add", "origin", "https://github.com/test/project"])
            .unwrap();
    }
    // Model a colocated jj repository without requiring jj to be installed in CI.
    repo.git(&["checkout", "--detach"]).unwrap();
    // Both packages must be updated even though comparing the first walks older commits.
    for name in ["one", "two"] {
        fs_err::write(
            repo.directory().join(name).join("src/lib.rs"),
            format!("// Fix {name}\n"),
        )
        .unwrap();
        repo.add_all_and_commit(&format!("fix: update {name}"))
            .unwrap();
    }
    let original_commit = repo.current_commit_hash().unwrap();

    run_workspace_update(&temp_dir, &repo, repo_url);

    for name in ["one", "two"] {
        let package_dir = repo.directory().join(name);
        let manifest = fs_err::read_to_string(package_dir.join("Cargo.toml")).unwrap();
        assert!(manifest.contains("version = \"0.1.1\""), "{manifest}");
        let changelog = fs_err::read_to_string(package_dir.join("CHANGELOG.md")).unwrap();
        assert!(changelog.contains(&format!("update {name}")), "{changelog}");
        let url = repo_url.unwrap_or("https://github.com/test/project");
        assert!(
            changelog.contains(&format!("{url}/compare/{name}-v0.1.0...{name}-v0.1.1")),
            "{changelog}"
        );
    }
    assert_eq!(repo.current_commit_hash().unwrap(), original_commit);
    assert!(repo.is_head_detached().unwrap());
}

#[test]
fn release_commits_leaves_filtered_workspace_unchanged() {
    let (temp_dir, repo) = workspace_with_feat_release_commits_filter(&[
        ("one", "version.workspace = true\n"),
        ("two", "version.workspace = true\n"),
    ]);
    change_package(&repo, "one", "fix: update one");
    change_package(&repo, "two", "chore: update two");

    run_workspace_update(&temp_dir, &repo, None);

    // Everything was committed before the update, so a clean repository proves
    // that neither Cargo.toml nor Cargo.lock was touched.
    repo.is_clean().unwrap();
    assert_locked_versions(repo.directory(), &[("one", "1.0.0"), ("two", "1.0.0")]);
}

#[test]
fn release_commits_preserves_shared_workspace_version_calculation() {
    let (temp_dir, repo) = workspace_with_feat_release_commits_filter(&[
        ("one", "version.workspace = true\n"),
        ("two", "version.workspace = true\n"),
    ]);
    change_package(&repo, "one", "feat: update one");
    change_package(&repo, "two", "fix!: update two");

    run_workspace_update(&temp_dir, &repo, None);

    // Changing the shared version also changes the filtered sibling's version,
    // so its breaking change still determines the workspace version.
    assert_locked_versions(repo.directory(), &[("one", "2.0.0"), ("two", "2.0.0")]);
    let changelog = fs_err::read_to_string(repo.directory().join("one/CHANGELOG.md")).unwrap();
    assert!(changelog.contains("## [2.0.0]"), "{changelog}");
}

#[test]
fn release_commits_does_not_bump_workspace_for_independent_release() {
    let (temp_dir, repo) = workspace_with_feat_release_commits_filter(&[
        ("one", "version.workspace = true\n"),
        ("two", "version = \"1.0.0\"\n"),
    ]);
    change_package(&repo, "one", "fix: update one");
    change_package(&repo, "two", "feat: update two");

    run_workspace_update(&temp_dir, &repo, None);

    // `one` inherits the workspace version, so it staying at 1.0.0 proves the
    // workspace version was not bumped.
    assert_locked_versions(repo.directory(), &[("one", "1.0.0"), ("two", "1.1.0")]);
    assert!(!repo.directory().join("one/CHANGELOG.md").exists());
    assert!(repo.directory().join("two/CHANGELOG.md").exists());
}

#[test]
fn release_commits_keeps_workspace_bump_for_dependency_updates() {
    let (temp_dir, repo) = workspace_with_feat_release_commits_filter(&[
        (
            "one",
            "version.workspace = true\n[dependencies]\ntwo = { path = \"../two\", version = \"=1.0.0\" }\n",
        ),
        ("two", "version = \"1.0.0\"\n"),
    ]);
    change_package(&repo, "one", "fix: update one");
    change_package(&repo, "two", "feat: update two");

    run_workspace_update(&temp_dir, &repo, None);

    // Although its own commits are filtered out, `one` must be updated because
    // its dependency requirement changes when `two` is released.
    assert_locked_versions(repo.directory(), &[("one", "1.0.1"), ("two", "1.1.0")]);
    let changelog = fs_err::read_to_string(repo.directory().join("one/CHANGELOG.md")).unwrap();
    assert!(changelog.contains("## [1.0.1]"), "{changelog}");
}

#[test]
fn private_cascade_preserves_requirements_and_explicit_releases() {
    // Both inherited and exact path versions must move without inventing releases.
    let (temp, repo) = released_workspace(
        &[
            ("base", "version.workspace = true\npublish = false\n"),
            ("sibling", "version.workspace = true\npublish = []\n"),
            (
                "internal",
                "version = \"1.0.0\"\npublish = false\n[dependencies]\nbase = { path = \"../base\", version = \"=1.0.0\" }\n",
            ),
            (
                "binary",
                "version = \"1.0.0\"\npublish = false\n[dependencies]\nsibling = { path = \"../sibling\", version = \"=1.0.0\" }\n",
            ),
        ],
        "\n[workspace.package]\nversion = \"1.0.0\"\n",
        "[workspace]\ngit_only = true\nsemver_check = false\ndependent_update = false\n[[package]]\nname = \"binary\"\ndependent_update = true\n",
    );
    change_package(&repo, "base", "feat: change base");
    let output = release_plz_cmd(&temp.path().join("target"))
        .current_dir(repo.directory())
        .arg("update")
        .env("CARGO_NET_OFFLINE", "true")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let summary = String::from_utf8(output).unwrap();
    assert_locked_versions(
        repo.directory(),
        &[
            ("base", "1.1.0"),
            ("sibling", "1.1.0"),
            ("internal", "1.0.0"),
            ("binary", "1.0.1"),
        ],
    );
    for (name, released) in [
        ("base", true),
        ("binary", true),
        ("internal", false),
        ("sibling", false),
    ] {
        assert_eq!(
            repo.directory().join(name).join("CHANGELOG.md").exists(),
            released,
            "{name}: {summary}"
        );
        assert_eq!(
            summary.contains(&format!("`{name}`:")),
            released,
            "{summary}"
        );
    }
}

#[test]
fn dependency_updates_match_renamed_packages_among_unrelated_updates() {
    let (temp_dir, repo) = released_workspace(
        &[
            ("support", "version = \"1.0.0\"\n"),
            ("unrelated", "version = \"1.0.0\"\n"),
            (
                "consumer",
                "version = \"1.0.0\"\n[target.'cfg(unix)'.build-dependencies]\nshared.workspace = true\n",
            ),
        ],
        "[workspace.dependencies]\nshared = { package = \"support\", path = \"support\", version = \"=1.0.0\" }\n",
        "[workspace]\nsemver_check = false\n",
    );
    change_package(&repo, "support", "feat: update support");
    change_package(&repo, "unrelated", "fix: update unrelated");

    run_workspace_update(&temp_dir, &repo, None);

    assert_locked_versions(
        repo.directory(),
        &[
            ("support", "1.1.0"),
            ("unrelated", "1.0.1"),
            ("consumer", "1.0.1"),
        ],
    );
    let changelog = fs_err::read_to_string(repo.directory().join("consumer/CHANGELOG.md")).unwrap();
    assert!(
        changelog.contains("updated the following local packages: support"),
        "{changelog}"
    );
    assert!(!changelog.contains("unrelated"), "{changelog}");
}

#[test]
fn dependency_updates_preserve_shared_changelog_entries_and_previous_versions() {
    // Both packages are released as 1.0.1, the version of the entry that support
    // has just added to the shared changelog.
    update_shared_changelog(
        "fix: update support",
        "",
        &[
            "/compare/support-v1.0.0...support-v1.0.1",
            "/compare/consumer-v1.0.0...consumer-v1.0.1",
        ],
    );
}

#[test]
fn dependency_updates_preserve_shared_changelog_previous_versions_when_versions_differ() {
    update_shared_changelog(
        "feat: update support",
        "",
        &[
            "/compare/support-v1.0.0...support-v1.1.0",
            "/compare/consumer-v1.0.0...consumer-v1.0.1",
        ],
    );
}

#[test]
fn dependency_updates_pass_previous_versions_to_shared_changelog_template() {
    update_shared_changelog(
        "fix: update support",
        PREVIOUS_VERSION_CHANGELOG_CONFIG,
        &[
            "## [1.0.1] support previous=1.0.0",
            "## [1.0.1] consumer previous=1.0.0",
        ],
    );
}

#[test]
fn dependency_updates_pass_previous_versions_to_shared_changelog_template_when_versions_differ() {
    update_shared_changelog(
        "feat: update support",
        PREVIOUS_VERSION_CHANGELOG_CONFIG,
        &[
            "## [1.1.0] support previous=1.0.0",
            "## [1.0.1] consumer previous=1.0.0",
        ],
    );
}

#[test]
fn shared_changelog_previous_version_of_bumped_package_is_its_registry_version() {
    let (temp_dir, repo) = released_workspace(
        &[
            ("published", "version.workspace = true\n"),
            ("unpublished", "version.workspace = true\n"),
        ],
        "\n[workspace.package]\nversion = \"1.0.0\"\n",
        &format!(
            "[workspace]\nsemver_check = false\nchangelog_path = \"CHANGELOG.md\"\n{PREVIOUS_VERSION_CHANGELOG_CONFIG}"
        ),
    );
    // Bump the workspace version, but only publish `published` at 1.1.0.
    set_workspace_version(&repo, "1.0.0", "1.1.0");
    repo.tag_lightweight("published-v1.1.0").unwrap();
    let registry_dir = temp_dir.path().join("registry");
    let path = registry_dir.join("published/Cargo.toml");
    let manifest = fs_err::read_to_string(&path).unwrap();
    fs_err::write(
        path,
        manifest.replace("version.workspace = true", "version = \"1.1.0\""),
    )
    .unwrap();
    generate_lockfile(&registry_dir);
    change_package(&repo, "published", "fix: update published");
    change_package(&repo, "unpublished", "fix: update unpublished");

    let summary = run_workspace_update(&temp_dir, &repo, None);

    assert!(
        summary.contains("`unpublished`: 1.0.0 -> 1.1.1"),
        "{summary}"
    );
    let changelog = fs_err::read_to_string(repo.directory().join("CHANGELOG.md")).unwrap();
    // `unpublished` never released 1.1.0, its local version.
    for line in [
        "## [1.1.1] published previous=1.1.0",
        "## [1.1.1] unpublished previous=1.0.0",
    ] {
        assert!(changelog.contains(line), "{line}: {changelog}");
    }
}

/// Renders the package name and its previous version in each release header.
const PREVIOUS_VERSION_CHANGELOG_CONFIG: &str = r#"
[changelog]
body = """
## [{{ version }}] {{ package }} previous={{ previous.version | default(value="none") }}
{% for commit in commits %}- {{ commit.message }}
{% endfor %}
"""
"#;

/// Releases `support` with `support_commit` and its dependent `consumer`, which
/// share a changelog, and checks that the changelog keeps the entries of both
/// packages and contains every `expected` line.
fn update_shared_changelog(support_commit: &str, changelog_config: &str, expected: &[&str]) {
    let (temp_dir, repo) = released_workspace(
        &[
            ("support", "version = \"1.0.0\"\n"),
            (
                "consumer",
                "version = \"1.0.0\"\n[dependencies]\nsupport = { path = \"../support\", version = \"=1.0.0\" }\n",
            ),
        ],
        "",
        &format!(
            "[workspace]\nsemver_check = false\nchangelog_path = \"CHANGELOG.md\"\n{changelog_config}"
        ),
    );
    change_package(&repo, "support", support_commit);

    run_workspace_update(&temp_dir, &repo, None);

    let changelog = fs_err::read_to_string(repo.directory().join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("update support"), "{changelog}");
    assert!(
        changelog.contains("updated the following local packages: support"),
        "{changelog}"
    );
    for line in expected {
        assert!(changelog.contains(line), "{line}: {changelog}");
    }
}

#[test]
fn shared_changelog_keeps_entry_matching_another_package_release() {
    let (temp_dir, repo) = released_workspace(
        &[
            ("support", "version = \"1.0.1\"\n"),
            (
                "consumer",
                "version = \"1.0.0\"\n[dependencies]\nsupport = { path = \"../support\", version = \"1.0.1\" }\n",
            ),
        ],
        "",
        "[workspace]\nsemver_check = false\nchangelog_path = \"CHANGELOG.md\"\n",
    );
    // The latest entry of the shared changelog belongs to `support`, but it has
    // the version that `consumer` is about to release.
    fs_err::write(
        repo.directory().join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [1.0.1] - 2026-01-01\n\n- release support\n",
    )
    .unwrap();
    repo.add_all_and_commit("chore: release").unwrap();
    change_package(&repo, "support", "fix: update support");
    change_package(&repo, "consumer", "fix: update consumer");

    let summary = run_workspace_update(&temp_dir, &repo, None);

    assert!(summary.contains("`consumer`: 1.0.0 -> 1.0.1"), "{summary}");
    let changelog = fs_err::read_to_string(repo.directory().join("CHANGELOG.md")).unwrap();
    for entry in ["update support", "update consumer", "release support"] {
        assert!(changelog.contains(entry), "{changelog}");
    }
}

#[test]
fn workspace_changelog_keeps_package_histories() {
    // Independent versions must not be presented as one artificial release.
    let (temp, repo) = released_workspace(
        &[
            ("beta", "version = \"2.0.0\""),
            ("alpha", "version = \"1.0.0\""),
            ("hidden", "version = \"1.0.0\""),
        ],
        "",
        "[workspace]\nsemver_check = false\nworkspace_changelog = \"CHANGELOG.md\"\n[[package]]\nname = \"hidden\"\nchangelog_update = false\n",
    );
    let root = repo.directory().join("CHANGELOG.md");
    let alpha = repo.directory().join("alpha/CHANGELOG.md");
    fs_err::write(
        &root,
        "# Changelog\n\nOverview\n\n## Previous\n\nOlder notes\n",
    )
    .unwrap();
    fs_err::write(&alpha, "# Changelog\n\n## [1.0.0]\n\nOld alpha entry\n").unwrap();
    repo.add_all_and_commit("docs: keep history").unwrap();
    change_package(&repo, "beta", "fix: repair beta");
    change_package(&repo, "alpha", "feat: enhance alpha");
    change_package(&repo, "hidden", "fix: internal only");
    workspace_update_command(&temp, &repo)
        .args(["--release-date", "2026-03-01"])
        .assert()
        .success();
    let history = fs_err::read_to_string(alpha).unwrap();
    assert!(
        history.contains("enhance alpha") && history.contains("Old alpha entry"),
        "{history}"
    );
    assert!(!history.contains("repair beta"));
    let other = fs_err::read_to_string(repo.directory().join("beta/CHANGELOG.md")).unwrap();
    assert!(other.contains("repair beta") && !other.contains("enhance alpha"));
    let log = fs_err::read_to_string(root).unwrap();
    assert!(
        log.starts_with("# Changelog\n\nOverview\n\n## 2026-03-01\n\n### alpha v1.1.0\n"),
        "{log}"
    );
    assert!(
        log.contains("### beta v2.0.1") && log.contains("#### Fixed"),
        "{log}"
    );
    assert!(log.ends_with("## Previous\n\nOlder notes\n"));
    assert_eq!(log.matches("enhance alpha").count(), 1);
    assert_eq!(log.matches("repair beta").count(), 1);
    assert!(!log.contains("Old alpha entry") && !log.contains("internal only"));
}

#[test]
fn workspace_changelog_summarizes_shared_versions_once() {
    // Both crates inherit the same version but have independent changelogs.
    let (temp, repo) = released_workspace(
        &[
            ("one", "version.workspace = true"),
            ("two", "version.workspace = true"),
        ],
        "\n[workspace.package]\nversion = \"1.0.0\"\n",
        "[workspace]\nsemver_check = false\nworkspace_changelog = \"NEWS.md\"\n",
    );
    change_package(&repo, "one", "fix: repair first");
    change_package(&repo, "two", "feat: enhance second");
    run_workspace_update(&temp, &repo, None);
    let path = repo.directory().join("NEWS.md");
    let log = fs_err::read_to_string(&path).unwrap();
    assert!(log.starts_with("# Changelog\n\n## v1.1.0 - "), "{log}");
    assert!(log.contains("### one v1.1.0") && log.contains("### two v1.1.0"));
    repo.add_all_and_commit("chore: prepare release").unwrap();
    run_workspace_update(&temp, &repo, None);
    assert_eq!(fs_err::read_to_string(path).unwrap(), log);
}

#[test]
fn workspace_changelog_rejects_a_package_path_before_writing() {
    // Even an unchanged member's history must not be replaced by the summary.
    let (temp, repo) = released_workspace(
        &[
            ("one", "version = \"1.0.0\""),
            ("two", "version = \"1.0.0\""),
        ],
        "",
        "[workspace]\nsemver_check = false\nworkspace_changelog = \"./two/CHANGELOG.md\"\n",
    );
    change_package(&repo, "one", "fix: update one");
    let failure = workspace_update_command(&temp, &repo).assert().failure();
    let error = String::from_utf8_lossy(&failure.get_output().stderr);
    assert!(error.contains("workspace_changelog"), "{error}");
    assert_locked_versions(repo.directory(), &[("one", "1.0.0"), ("two", "1.0.0")]);
    assert!(!repo.directory().join("two/CHANGELOG.md").exists());
}

#[test]
fn dependency_updates_propagate_through_the_shared_workspace_version() {
    update_through_shared_workspace_version("", None, "1.0.1", true);
}

#[test]
fn dependency_updates_propagate_through_a_release_commits_filtered_sibling() {
    update_through_shared_workspace_version("release_commits = \"^feat:\"\n", None, "1.0.1", false);
}

#[test]
fn dependency_updates_propagate_through_a_breaking_filtered_sibling() {
    // A filtered breaking change still determines the shared version once
    // the consumer needs a dependency-only release.
    let (_temp_dir, repo) = update_through_shared_workspace_version(
        "release_commits = \"^feat:\"\n",
        Some("fix!: update sibling"),
        "2.0.0",
        false,
    );
    let changelog = fs_err::read_to_string(repo.directory().join("consumer/CHANGELOG.md")).unwrap();
    assert!(!changelog.contains("## [1.0.1]"), "{changelog}");
}

#[test]
fn dependency_updates_propagate_through_a_release_disabled_sibling() {
    update_through_shared_workspace_version(
        "[[package]]\nname = \"sibling\"\nrelease = false\n",
        None,
        "1.0.1",
        false,
    );
}

/// Updates a workspace after a `feat:` commit to `support` and, if given,
/// `sibling_commit` to `sibling`. `consumer` depends on `support` and shares the
/// workspace version with `sibling`, which `downstream` depends on, so the
/// release of `support` must reach `downstream` even when `release_sibling` is
/// false.
fn update_through_shared_workspace_version(
    release_plz_toml: &str,
    sibling_commit: Option<&str>,
    shared_version: &str,
    release_sibling: bool,
) -> (Utf8TempDir, Repo) {
    let (temp_dir, repo) = released_workspace(
        &[
            ("support", "version = \"1.0.0\"\n"),
            (
                "consumer",
                "version.workspace = true\n[dependencies]\nsupport = { path = \"../support\", version = \"=1.0.0\" }\n",
            ),
            ("sibling", "version.workspace = true\n"),
            (
                "downstream",
                "version = \"1.0.0\"\n[dependencies]\nsibling = { path = \"../sibling\", version = \"=1.0.0\" }\n",
            ),
        ],
        "\n[workspace.package]\nversion = \"1.0.0\"\n",
        &format!("[workspace]\nsemver_check = false\n{release_plz_toml}"),
    );
    change_package(&repo, "support", "feat: update support");
    if let Some(commit_message) = sibling_commit {
        change_package(&repo, "sibling", commit_message);
    }

    let summary = run_workspace_update(&temp_dir, &repo, None);

    assert_locked_versions(
        repo.directory(),
        &[
            ("support", "1.1.0"),
            ("consumer", shared_version),
            ("sibling", shared_version),
            ("downstream", "1.0.1"),
        ],
    );
    let mut released = vec![("consumer", shared_version), ("downstream", "1.0.1")];
    if release_sibling {
        released.push(("sibling", shared_version));
    } else {
        // Skipping the sibling's release doesn't stop its inherited version from
        // changing, which must still propagate to downstream.
        assert!(!repo.directory().join("sibling/CHANGELOG.md").exists());
        assert!(!summary.contains("`sibling`"), "{summary}");
    }
    for (name, version) in released {
        let changelog =
            fs_err::read_to_string(repo.directory().join(name).join("CHANGELOG.md")).unwrap();
        assert!(
            changelog.contains(&format!("## [{version}]")),
            "{name}: {changelog}"
        );
        assert!(
            summary.contains(&format!("`{name}`: 1.0.0 -> {version}")),
            "{summary}"
        );
    }
    (temp_dir, repo)
}

#[test]
fn dependency_updates_respect_prerelease_workspace_versions() {
    update_workspace_version_consumer("", "1.0.0-alpha.1", None, "1.0.0-alpha.2");
}

#[test]
fn dependency_updates_respect_pre_bumped_workspace_versions() {
    update_workspace_version_consumer("", "1.0.0", Some("1.1.0"), "1.1.0");
}

#[test]
fn dependency_updates_respect_pre_bumped_workspace_versions_with_release_commits_filter() {
    update_workspace_version_consumer(
        "release_commits = \"^feat:\"\n",
        "1.0.0",
        Some("1.1.0"),
        "1.1.0",
    );
}

#[test]
fn dependency_updates_bump_workspace_versions_whose_build_metadata_changed() {
    update_workspace_version_consumer(
        "",
        "0.2.0+sdk-1.4.363",
        Some("0.2.0+sdk-1.4.370"),
        "0.2.1+sdk-1.4.370",
    );
}

/// Releases `support` in a workspace published at `published_version`, whose
/// `consumer` depends on `support` and inherits the workspace version, which is
/// manually set to `bumped_version` after the release, if any.
fn update_workspace_version_consumer(
    release_plz_toml: &str,
    published_version: &str,
    bumped_version: Option<&str>,
    next_version: &str,
) {
    let (temp_dir, repo) = released_workspace(
        &[
            ("support", "version = \"1.0.0\"\n"),
            (
                "consumer",
                "version.workspace = true\n[dependencies]\nsupport = { path = \"../support\", version = \"=1.0.0\" }\n",
            ),
        ],
        &format!("\n[workspace.package]\nversion = \"{published_version}\"\n"),
        &format!("[workspace]\nsemver_check = false\n{release_plz_toml}"),
    );
    if let Some(bumped_version) = bumped_version {
        set_workspace_version(&repo, published_version, bumped_version);
    }
    change_package(&repo, "support", "feat: update support");

    let summary = run_workspace_update(&temp_dir, &repo, None);

    assert_locked_versions(
        repo.directory(),
        &[("consumer", next_version), ("support", "1.1.0")],
    );
    assert!(
        summary.contains(&format!(
            "`consumer`: {published_version} -> {next_version}"
        )),
        "{summary}"
    );
    let changelog = fs_err::read_to_string(repo.directory().join("consumer/CHANGELOG.md")).unwrap();
    assert!(
        changelog.contains(&format!("## [{next_version}]")),
        "{changelog}"
    );
}

/// Creates a workspace at `1.0.0` whose packages are already tagged as released
/// and whose config only treats `feat:` commits as release commits.
fn workspace_with_feat_release_commits_filter(packages: &[(&str, &str)]) -> (Utf8TempDir, Repo) {
    released_workspace(
        packages,
        "\n[workspace.package]\nversion = \"1.0.0\"\n",
        "[workspace]\nsemver_check = false\nrelease_commits = \"^feat:\"\n",
    )
}

/// A `git_only` package with a path dependency inside a submodule: the
/// reconstructed release needs the submodule's files, as the working copy has
/// them, to list the files of the released package.
#[test]
fn git_only_update_reconstructs_initialized_submodules() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    release_then_fix(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// Cargo can list this package despite the stale section's missing URL value.
/// Without a gitlink, reconstruction must not try to interpret that value.
#[test]
fn git_only_update_ignores_invalid_gitmodules_without_gitlinks() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let repo = git_only_app(temp_dir.path(), "");
    let path = repo.directory().join(".gitmodules");
    fs_err::write(&path, "[submodule \"stale\"]\npath = dep\nurl\n").unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: track stale metadata")
        .unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();
    fs_err::remove_file(path).unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule path is used verbatim, so one with repeated spaces and glob
/// characters is still checked out in the release.
#[test]
fn git_only_update_reconstructs_submodules_at_unusual_paths() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(
        temp_dir.path(),
        "dep = { path = \"vendor/two  spaces[1]\" }",
    );
    add_submodule(&repo, dep.directory(), "vendor/two  spaces[1]");
    release_then_fix(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// The release's gitlink decides what is checked out, whatever update
/// procedure the working copy configures for the submodule.
#[test]
fn git_only_update_reconstructs_submodules_whose_update_is_none() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    repo.git(&["config", "submodule.vendor/dep.update", "none"])
        .unwrap();
    release_then_fix(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A nested submodule the working copy leaves uninitialized is not fetched,
/// so its repository being unreachable does not stop the update.
#[test]
fn git_only_update_skips_uninitialized_nested_submodules() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let inner_dir = temp_dir.path().join("inner");
    crate_repo(&inner_dir, "inner", "");
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    add_submodule(&dep, &inner_dir, "inner");
    dep.add_all_and_commit("add inner").unwrap();
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    fs_err::remove_dir_all(&inner_dir).unwrap();
    release_then_fix(&repo);

    let trace = temp_dir.path().join("git.trace");
    git_only_update_cmd(&temp_dir, &repo)
        .env("GIT_TRACE", &trace)
        .assert()
        .success();
    assert_patch_version(&repo, "Cargo.toml");
    assert_only_parent_checked_out(&trace);
}

/// A configured mirror of the same parent must preserve a nested opt-out.
#[test]
fn git_only_update_skips_uninitialized_nested_submodules_on_a_mirror() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let inner = crate_repo(&temp_dir.path().join("inner"), "inner", "");
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    add_submodule(&dep, inner.directory(), "inner");
    dep.add_all_and_commit("add inner").unwrap();
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    repo.git(&["config", "submodule.vendor/dep.url", "file:///mirror"])
        .unwrap();
    fs_err::remove_dir_all(inner.directory()).unwrap();
    release_then_fix(&repo);
    let trace = temp_dir.path().join("git.trace");
    release_plz_cmd(&temp_dir.path().join("target"))
        .current_dir(repo.directory())
        .env("GIT_TRACE", &trace)
        .arg("update")
        .assert()
        .success();
    assert_only_parent_checked_out(&trace);
}

fn assert_only_parent_checked_out(trace: &Utf8Path) {
    let calls = fs_err::read_to_string(trace).unwrap();
    assert!(
        calls.contains("submodule update --checkout -- vendor/dep"),
        "{calls}"
    );
    assert!(
        !calls.contains("submodule update --checkout -- inner"),
        "{calls}"
    );
}

/// A token introduced by rewriting a working-copy path must not enter diagnostics.
#[test]
fn git_only_update_withholds_rewritten_checkout_paths() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"dep\" }");
    add_submodule(&repo, dep.directory(), "dep");
    release_then_fix(&repo);
    fs_err::remove_dir_all(dep.directory()).unwrap();
    // insteadOf matches a literal prefix. Windows canonicalization can add a
    // verbatim prefix and expand short names that Git keeps in the worktree root.
    let checked_out = release_plz_core::root_repo_path_from_manifest_dir(repo.directory())
        .unwrap()
        .join("dep");
    let result = release_plz_cmd(&temp_dir.path().join("target"))
        .current_dir(repo.directory())
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .env(
            "GIT_CONFIG_KEY_1",
            "url.file:///missing/PATHSECRET/dep.insteadOf",
        )
        .env("GIT_CONFIG_VALUE_1", checked_out)
        .arg("update")
        .assert()
        .failure();
    let logs = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(logs.contains("cannot check out submodule dep"), "{logs}");
    assert!(logs.contains("from the working copy"), "{logs}");
    assert!(logs.contains("<submodule URL>"), "{logs}");
    assert!(!logs.contains("PATHSECRET"), "{logs}");
}

/// A legacy selector for `git config` must not hide a repository's transport
/// denial when Git restores a nested submodule removed after the release.
#[test]
fn git_only_update_keeps_nested_transport_policy_with_git_config() {
    let (temp_dir, repo, global) = removed_nested_submodule();
    repo.git(&["config", "protocol.test-mirror.allow", "never"])
        .unwrap();
    let selector = temp_dir.path().join("empty.config");
    fs_err::write(&selector, "").unwrap();
    let result = git_only_update_cmd(&temp_dir, &repo)
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_CONFIG", &selector)
        .env("RELEASE_PLZ_LOG", "release_plz_core=warn")
        .assert()
        .success();
    assert_transport_denied(&result);
}

/// The release-pr copy has a different Git directory. A rule conditional
/// on the invoking checkout must still govern the historical nested fetch.
#[test]
fn git_only_release_pr_preserves_gitdir_transport_policy() {
    let (temp_dir, repo, global) = removed_nested_submodule();
    fs_err::write(
        repo.directory().join(".git/policy.inc"),
        "[protocol \"test-mirror\"]\nallow = never\n",
    )
    .unwrap();
    repo.git(&[
        "config",
        "includeIf.gitdir/i:**/invoking/project/.git.path",
        "./policy.inc",
    ])
    .unwrap();
    assert_eq!(
        repo.git(&["config", "--get", "protocol.test-mirror.allow"])
            .unwrap(),
        "never"
    );
    // Analyze the release without publishing a PR.
    fs_err::write(repo.directory().join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\nrelease_commits = \"^feat\"\n").unwrap();
    repo.add_all_and_commit("chore: release only features")
        .unwrap();
    let result = release_plz_cmd(&temp_dir.path().join("target"))
        .current_dir(repo.directory())
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("RELEASE_PLZ_LOG", "release_plz_core=warn")
        .args([
            "release-pr",
            "--forge",
            "gitea",
            "--repo-url",
            "http://127.0.0.1:0/group/repo",
            "--git-token",
            "fixture",
        ])
        .assert()
        .success();
    assert_transport_denied(&result);
}

fn removed_nested_submodule() -> (Utf8TempDir, Repo, Utf8PathBuf) {
    let temp_dir = Utf8TempDir::new().unwrap();
    let inner = crate_repo(&temp_dir.path().join("inner"), "inner", "");
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    add_submodule(&dep, inner.directory(), "inner");
    dep.git(&[
        "config",
        "-f",
        ".gitmodules",
        "submodule.inner.url",
        "test-mirror://example.invalid/inner",
    ])
    .unwrap();
    dep.add_all_and_commit("add inner").unwrap();
    let repo = git_only_app(&temp_dir.path().join("invoking"), "");
    add_submodule(&repo, dep.directory(), "dep");
    release_then_fix(&repo);
    repo.git(&["rm", "dep"]).unwrap();
    repo.add_all_and_commit("fix: remove dep").unwrap();

    // Unknown transports are already restricted in submodules by default.
    // The local denial must override an explicit global permission.
    let global = temp_dir.path().join("global.config");
    fs_err::write(
        &global,
        "[protocol \"file\"]\nallow = always\n[protocol \"test-mirror\"]\nallow = always\n",
    )
    .unwrap();
    (temp_dir, repo, global)
}

fn assert_transport_denied(result: &assert_cmd::assert::Assert) {
    let logs = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        logs.contains("transport 'test-mirror' not allowed"),
        "{logs}"
    );
}

/// A nested submodule the working copy has checked out is checked out in the
/// release too, as a dependency can live in it.
#[test]
fn git_only_update_reconstructs_initialized_nested_submodules() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let inner_dir = temp_dir.path().join("inner");
    crate_repo(&inner_dir, "inner", "");
    let dep = crate_repo(
        &temp_dir.path().join("dep"),
        "dep",
        "[dependencies]\ninner = { path = \"inner\" }\n",
    );
    add_submodule(&dep, &inner_dir, "inner");
    dep.add_all_and_commit("add inner").unwrap();
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "update",
        "--init",
        "--recursive",
    ])
    .unwrap();
    release_then_fix(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule whose repository was replaced after the release is fetched
/// from the repository the release records, which has the released commit.
#[test]
fn git_only_update_reconstructs_submodules_from_the_released_repository() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let old = crate_repo(&temp_dir.path().join("old"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, old.directory(), "vendor/dep");
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    let new = replace_dep_checkout(&temp_dir, &repo, &old);
    repo.git(&[
        "submodule",
        "set-url",
        "vendor/dep",
        new.directory().as_str(),
    ])
    .unwrap();
    repo.add_all_and_commit("chore: replace dep repository")
        .unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule moved after the release is the same submodule, under the
/// same name: it is checked out at the path the release records.
#[test]
fn git_only_update_reconstructs_moved_submodules() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    // `app` inherits the dependency, so moving it leaves `app`'s manifest as
    // released and its files are compared with the release's.
    let dir = temp_dir.path().join("project");
    fs_err::create_dir_all(dir.join("app/src")).unwrap();
    fs_err::write(
        dir.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\ndep = { workspace = true }\n",
    )
    .unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Initial release\n").unwrap();
    let workspace = |path: &str| {
        format!(
            "[workspace]\nmembers = [\"app\"]\nexclude = [\"vendor\", \"third\"]\nresolver = \"3\"\n\n\
             [workspace.dependencies]\ndep = {{ path = \"{path}\" }}\n"
        )
    };
    fs_err::write(dir.join("Cargo.toml"), workspace("vendor/dep")).unwrap();
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    let repo = Repo::init(&dir);
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    fs_err::create_dir(dir.join("third")).unwrap();
    repo.git(&["mv", "vendor/dep", "third/dep"]).unwrap();
    fs_err::write(dir.join("Cargo.toml"), workspace("third/dep")).unwrap();
    repo.add_all_and_commit("chore: move dep").unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// A submodule removed after the release is still checked out in the release,
/// which can need it: here another workspace member depended on it.
#[test]
fn git_only_update_reconstructs_submodules_removed_since() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let dir = temp_dir.path().join("project");
    for (member, dependencies) in [("app", ""), ("b", "dep = { path = \"../vendor/dep\" }")] {
        fs_err::create_dir_all(dir.join(member).join("src")).unwrap();
        fs_err::write(
            dir.join(member).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{member}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n\n[dependencies]\n{dependencies}\n"
            ),
        )
        .unwrap();
        fs_err::write(dir.join(member).join("src/lib.rs"), "// Initial release\n").unwrap();
    }
    fs_err::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"b\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    let repo = Repo::init(&dir);
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "vendor/dep"]).unwrap();
    fs_err::write(
        dir.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    )
    .unwrap();
    generate_lockfile(&dir);
    repo.add_all_and_commit("fix: drop dep").unwrap();
    // As in a fresh clone, which has no trace of the removed submodule.
    repo.git(&["config", "--remove-section", "submodule.vendor/dep"])
        .unwrap();
    fs_err::remove_dir_all(dir.join(".git/modules/vendor")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// A submodule removed after the release that nothing needs can be
/// unreachable: the update still succeeds.
#[test]
fn git_only_update_tolerates_unreachable_submodules_removed_since() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let extra_dir = temp_dir.path().join("extra");
    crate_repo(&extra_dir, "extra", "");
    let dir = temp_dir.path().join("project");
    fs_err::create_dir_all(dir.join("app/src")).unwrap();
    fs_err::write(
        dir.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    )
    .unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Initial release\n").unwrap();
    fs_err::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nexclude = [\"extra\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    let repo = Repo::init(&dir);
    add_submodule(&repo, &extra_dir, "extra");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add extra").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();
    repo.git(&["rm", "extra"]).unwrap();
    repo.add_all_and_commit("chore: remove extra").unwrap();
    // As in a fresh clone, which has no trace of the removed submodule.
    repo.git(&["config", "--remove-section", "submodule.extra"])
        .unwrap();
    fs_err::remove_dir_all(dir.join(".git/modules/extra")).unwrap();
    fs_err::remove_dir_all(&extra_dir).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// Cargo packages what a symlink points to. When that is a file of a submodule,
/// moving the submodule changes the package only if it changes that file.
#[cfg(unix)]
#[test]
fn moving_a_submodule_releases_the_package_only_when_a_linked_file_changes() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());

    move_schemas(
        &schemas,
        &repo,
        "unrelated.txt",
        "fix: take unrelated schemas",
    );
    // The updater compares lockfiles by dependency, not by content.
    move_schemas(&schemas, &repo, "Cargo.lock", "fix: take a schema lockfile");
    git_only_update_cmd(&temp_dir, &repo).assert().success();
    assert!(
        repo.is_clean().is_ok(),
        "an unrelated move is not a release"
    );

    move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
    // The package differs from the release at this commit too, but the commit
    // itself changes none of its files.
    move_schemas(&schemas, &repo, "later.txt", "fix: take later schemas");
    git_only_update_cmd(&temp_dir, &repo).assert().success();
    assert_released_app_schema_only(&repo);
}

/// Git leaves a submodule configured to be ignored out of the files a commit
/// changed. Its moves are still those of the package.
#[cfg(unix)]
#[test]
fn moving_an_ignored_submodule_releases_the_package() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());
    move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
    move_schemas(&schemas, &repo, "later.txt", "fix: take later schemas");
    repo.git(&["config", "submodule.schemas.ignore", "all"])
        .unwrap();

    git_only_update_cmd(&temp_dir, &repo).assert().success();
    assert_released_app_schema_only(&repo);
}

/// A shallow submodule lacks the commits it moved from: they are fetched to
/// tell which files a move changed.
#[cfg(unix)]
#[test]
fn moving_a_shallow_submodule_attributes_only_moves_of_linked_files() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());
    move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
    move_schemas(&schemas, &repo, "later.txt", "fix: take later schemas");
    make_schemas_shallow(&schemas, &repo);

    git_only_update_cmd(&temp_dir, &repo).assert().success();
    assert_released_app_schema_only(&repo);
}

/// Leave `repo`'s submodule with the commit it is at alone. Return the one it
/// moved from.
#[cfg(unix)]
fn make_schemas_shallow(schemas: &Repo, repo: &Repo) -> String {
    let previous = repo.git(&["rev-parse", "HEAD^:schemas"]).unwrap();
    repo.git(&["submodule", "deinit", "-f", "schemas"]).unwrap();
    fs_err::remove_dir_all(repo.directory().join(".git/modules/schemas")).unwrap();
    // A plain local path would cause Git to ignore --depth.
    let url = url::Url::from_directory_path(schemas.directory()).unwrap();
    repo.git(&["config", "submodule.schemas.url", url.as_str()])
        .unwrap();
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "update",
        "--init",
        "--depth=1",
        "--",
        "schemas",
    ])
    .unwrap();
    let checkout = repo.directory().join("schemas");
    assert!(git_cmd::git_in_dir(&checkout, &["cat-file", "-e", &previous]).is_err());
    previous
}

/// Git skips an inactive submodule and still succeeds. Its files would be
/// those of another commit than the one compared.
#[cfg(unix)]
#[test]
fn update_fails_when_a_linked_submodule_stays_at_another_commit() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());
    move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
    let previous = repo.git(&["rev-parse", "HEAD:schemas"]).unwrap();
    move_schemas(&schemas, &repo, "later.txt", "fix: take later schemas");
    repo.git(&["config", "submodule.schemas.active", "false"])
        .unwrap();

    let output = git_only_update_cmd(&temp_dir, &repo).assert().failure();
    let logs = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        logs.contains(&format!("submodule schemas is not at {previous}")),
        "{logs}"
    );
}

/// A packaged link can lead through another link in the submodule, to a file or
/// to a directory. Pointing that one elsewhere changes the package.
#[cfg(unix)]
#[test]
fn moving_a_submodule_releases_the_package_when_a_link_in_it_changes() {
    for (link, old, new) in [
        ("../schemas/current", "v1/app.txt", "v2/app.txt"),
        ("../schemas/current/app.txt", "v1", "v2"),
    ] {
        let temp_dir = Utf8TempDir::new().unwrap();
        let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());
        for (version, content) in [("v1", "one\n"), ("v2", "two\n")] {
            let directory = schemas.directory().join(version);
            fs_err::create_dir(&directory).unwrap();
            fs_err::write(directory.join("app.txt"), content).unwrap();
        }
        let current = schemas.directory().join("current");
        std::os::unix::fs::symlink(old, &current).unwrap();
        move_schemas(&schemas, &repo, "unrelated.txt", "chore: add versions");
        let packaged = repo.directory().join("app/schema.txt");
        fs_err::remove_file(&packaged).unwrap();
        std::os::unix::fs::symlink(link, &packaged).unwrap();
        repo.add_all_and_commit("chore: link the current schema")
            .unwrap();
        repo.git(&["tag", "-f", "v0.1.0"]).unwrap();

        fs_err::remove_file(&current).unwrap();
        std::os::unix::fs::symlink(new, &current).unwrap();
        move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
        move_schemas(&schemas, &repo, "later.txt", "fix: take later schemas");

        git_only_update_cmd(&temp_dir, &repo).assert().success();
        assert_released_app_schema_only(&repo);
    }
}

/// A link of the submodule that no packaged link leads through is not part of
/// the package, even when it points to a file that is.
#[cfg(unix)]
#[test]
fn moving_a_submodule_ignores_links_the_package_does_not_follow() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());
    move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
    let alias = schemas.directory().join("alias");
    std::os::unix::fs::symlink("app.txt", &alias).unwrap();
    move_schemas(&schemas, &repo, "later.txt", "fix: take later schemas");

    git_only_update_cmd(&temp_dir, &repo).assert().success();
    assert_released_app_schema_only(&repo);
}

/// A packaged link can lead through one submodule into another. A move of
/// either changes the package.
#[cfg(unix)]
#[test]
fn moving_a_submodule_releases_the_package_linking_through_it_to_another() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());
    let versions = crate_repo(&temp_dir.path().join("versions"), "versions", "");
    fs_err::write(versions.directory().join("v1.txt"), "one\n").unwrap();
    fs_err::write(versions.directory().join("v2.txt"), "two\n").unwrap();
    versions.add_all_and_commit("add versions").unwrap();
    add_submodule(&repo, versions.directory(), "versions");
    let current = schemas.directory().join("current");
    std::os::unix::fs::symlink("../versions/v1.txt", &current).unwrap();
    move_schemas(&schemas, &repo, "unrelated.txt", "chore: add versions");
    let packaged = repo.directory().join("app/schema.txt");
    fs_err::remove_file(&packaged).unwrap();
    std::os::unix::fs::symlink("../schemas/current", &packaged).unwrap();
    // The lockfile is no change to the package, and leaves the chain of links
    // as the only way into `schemas`.
    fs_err::remove_file(repo.directory().join("app/Cargo.lock")).unwrap();
    repo.add_all_and_commit("chore: link the current schema")
        .unwrap();
    repo.git(&["tag", "-f", "v0.1.0"]).unwrap();

    fs_err::remove_file(&current).unwrap();
    std::os::unix::fs::symlink("../versions/v2.txt", &current).unwrap();
    move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
    move_schemas(&schemas, &repo, "later.txt", "fix: take later schemas");

    git_only_update_cmd(&temp_dir, &repo).assert().success();
    assert_released_app_schema_only(&repo);
}

/// Which files a move changed is unknown without the commit it moved from. The
/// error names no token its URL can carry.
#[cfg(unix)]
#[test]
fn update_fails_when_the_commit_a_submodule_moved_from_cannot_be_fetched() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let (schemas, repo) = released_app_with_linked_schemas(temp_dir.path());
    // Without the submodules of the release, only the move needs its commit.
    fs_err::write(
        repo.directory().join("release-plz.toml"),
        "[workspace]\ngit_only = true\ngit_only_submodules = \"none\"\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    fs_err::write(repo.directory().join("app/src/lib.rs"), "pub fn new() {}\n").unwrap();
    move_schemas(&schemas, &repo, "app.txt", "fix: take the app schema");
    let previous = make_schemas_shallow(&schemas, &repo);
    git_cmd::git_in_dir(
        &repo.directory().join("schemas"),
        &[
            "remote",
            "set-url",
            "origin",
            "file:///missing/PATHSECRET/schemas",
        ],
    )
    .unwrap();

    let output = git_only_update_cmd(&temp_dir, &repo).assert().failure();
    let logs = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        logs.contains(&format!(
            "cannot fetch commit {previous} of submodule schemas"
        )),
        "{logs}"
    );
    assert!(logs.contains("<submodule URL>"), "{logs}");
    assert!(!logs.contains("PATHSECRET"), "{logs}");
}

/// Before a linked submodule was added, its path can have been an ordinary
/// directory: those commits record no commit to check out there.
#[cfg(unix)]
#[test]
fn update_compares_commits_from_before_a_directory_became_a_linked_submodule() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let schemas = crate_repo(&temp_dir.path().join("schemas"), "schemas", "");
    fs_err::write(schemas.directory().join("app.txt"), "one\n").unwrap();
    schemas.add_all_and_commit("add app schema").unwrap();
    let repo = git_only_app(temp_dir.path(), "");
    let directory = repo.directory().join("schemas");
    fs_err::create_dir(&directory).unwrap();
    fs_err::write(directory.join("old.txt"), "old\n").unwrap();
    repo.add_all_and_commit("chore: add schemas").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();
    fs_err::write(repo.directory().join("src/lib.rs"), "pub fn new() {}\n").unwrap();
    repo.add_all_and_commit("fix: change the code").unwrap();
    repo.git(&["rm", "-r", "-q", "schemas"]).unwrap();
    add_submodule(&repo, schemas.directory(), "schemas");
    fs_err::create_dir(repo.directory().join("linked")).unwrap();
    std::os::unix::fs::symlink(
        "../schemas/app.txt",
        repo.directory().join("linked/schema.txt"),
    )
    .unwrap();
    repo.add_all_and_commit("fix: link the schema").unwrap();

    git_only_update_cmd(&temp_dir, &repo).assert().success();
    let changelog = fs_err::read_to_string(repo.directory().join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("change the code"), "{changelog}");
    assert!(changelog.contains("link the schema"), "{changelog}");
}

/// A repository of schemas, and a project released with it as the submodule
/// `schemas`, to whose files the package `app` links.
#[cfg(unix)]
fn released_app_with_linked_schemas(parent: &Utf8Path) -> (Repo, Repo) {
    let schemas = crate_repo(&parent.join("schemas"), "schemas", "");
    fs_err::write(schemas.directory().join("app.txt"), "one\n").unwrap();
    fs_err::write(schemas.directory().join("Cargo.lock"), "one\n").unwrap();
    schemas.add_all_and_commit("add app schema").unwrap();

    let dir = parent.join("project");
    fs_err::create_dir_all(dir.join("app/src")).unwrap();
    fs_err::write(
        dir.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    )
    .unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "").unwrap();
    std::os::unix::fs::symlink("../schemas/app.txt", dir.join("app/schema.txt")).unwrap();
    std::os::unix::fs::symlink("../schemas/Cargo.lock", dir.join("app/Cargo.lock")).unwrap();
    fs_err::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nexclude = [\"schemas\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    let repo = Repo::init(&dir);
    add_submodule(&repo, schemas.directory(), "schemas");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add app").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();
    (schemas, repo)
}

/// Change `file` in `schemas` and commit the move of `repo`'s submodule to it.
#[cfg(unix)]
fn move_schemas(schemas: &Repo, repo: &Repo, file: &str, message: &str) {
    fs_err::write(schemas.directory().join(file), "two\n").unwrap();
    schemas.add_all_and_commit("change schema").unwrap();
    let commit = schemas.current_commit_hash().unwrap();
    let checkout = repo.directory().join("schemas");
    git_cmd::git_in_dir(&checkout, &["fetch", "-q", "origin"]).unwrap();
    git_cmd::git_in_dir(&checkout, &["checkout", "-q", &commit]).unwrap();
    repo.add_all_and_commit(message).unwrap();
}

/// `app` is released for the move that changed its linked schema alone.
#[cfg(unix)]
fn assert_released_app_schema_only(repo: &Repo) {
    assert_patch_version(repo, "app/Cargo.toml");
    let changelog = fs_err::read_to_string(repo.directory().join("app/CHANGELOG.md")).unwrap();
    assert!(changelog.contains("take the app schema"), "{changelog}");
    assert!(!changelog.contains("unrelated schemas"), "{changelog}");
    assert!(!changelog.contains("later schemas"), "{changelog}");
}

/// The working copy already holds the submodule's history: it is checked out
/// from there, so an unreachable remote, or one needing credentials only the
/// working copy's own fetch had, does not matter.
#[test]
fn git_only_update_reconstructs_submodules_from_the_working_copy() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    release_then_fix(&repo);
    fs_err::remove_dir_all(dep.directory()).unwrap();

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule name can contain `=`, which a `name=value` configuration
/// argument would split at.
#[test]
fn git_only_update_reconstructs_submodules_whose_name_has_an_equals_sign() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "add",
        "--name",
        "a=b",
        dep.directory().as_str(),
        "vendor/dep",
    ])
    .unwrap();
    release_then_fix(&repo);
    fs_err::remove_dir_all(dep.directory()).unwrap();

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// Submodules removed since the release are fetched one by one: an
/// unreachable one does not stop another the release needs.
#[test]
fn git_only_update_isolates_failures_of_submodules_removed_since() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let extra_dir = temp_dir.path().join("extra");
    crate_repo(&extra_dir, "extra", "");
    let dir = temp_dir.path().join("project");
    for (member, dependencies) in [("app", ""), ("b", "dep = { path = \"../vendor/dep\" }")] {
        fs_err::create_dir_all(dir.join(member).join("src")).unwrap();
        fs_err::write(
            dir.join(member).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{member}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n\n[dependencies]\n{dependencies}\n"
            ),
        )
        .unwrap();
        fs_err::write(dir.join(member).join("src/lib.rs"), "// Initial release\n").unwrap();
    }
    fs_err::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"b\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    let repo = Repo::init(&dir);
    // Sorted before `vendor/dep`, so a single command would try it first.
    add_submodule(&repo, &extra_dir, "vendor/a-extra");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add submodules").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "vendor/a-extra", "vendor/dep"]).unwrap();
    fs_err::write(
        dir.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    )
    .unwrap();
    generate_lockfile(&dir);
    repo.add_all_and_commit("fix: drop the submodules").unwrap();
    // As in a fresh clone, which has no trace of the removed submodules.
    for name in ["vendor/a-extra", "vendor/dep"] {
        repo.git(&["config", "--remove-section", &format!("submodule.{name}")])
            .unwrap();
    }
    fs_err::remove_dir_all(dir.join(".git/modules/vendor")).unwrap();
    fs_err::remove_dir_all(&extra_dir).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// Once a submodule's repository was replaced, the working copy's checkout
/// of it says nothing about the released repository's nested submodules:
/// one the release needs is fetched although the replacement leaves its
/// namesake uninitialized.
#[test]
fn git_only_update_reconstructs_nested_submodules_of_a_replaced_repository() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let inner_dir = temp_dir.path().join("inner");
    crate_repo(&inner_dir, "inner", "");
    let old = crate_repo(
        &temp_dir.path().join("old"),
        "dep",
        "[dependencies]\ninner = { path = \"inner\" }\n",
    );
    add_submodule(&old, &inner_dir, "inner");
    old.add_all_and_commit("add inner").unwrap();
    let new = crate_repo(&temp_dir.path().join("new"), "dep", "");
    add_submodule(&new, &inner_dir, "inner");
    new.add_all_and_commit("add inner").unwrap();

    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, old.directory(), "vendor/dep");
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "update",
        "--init",
        "--recursive",
    ])
    .unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    repo.git(&[
        "submodule",
        "set-url",
        "vendor/dep",
        new.directory().as_str(),
    ])
    .unwrap();
    let submodule = repo.directory().join("vendor/dep");
    git_cmd::git_in_dir(&submodule, &["submodule", "deinit", "-f", "inner"]).unwrap();
    git_cmd::git_in_dir(
        &submodule,
        &[
            ALLOW_FILE[0],
            ALLOW_FILE[1],
            "fetch",
            new.directory().as_str(),
        ],
    )
    .unwrap();
    git_cmd::git_in_dir(&submodule, &["checkout", "FETCH_HEAD"]).unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: replace dep repository")
        .unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule moved to a mirror of the same history is still checked out
/// from the working copy, which has the released commit, once the original
/// URL no longer answers.
#[test]
fn git_only_update_reconstructs_submodules_moved_to_a_mirror() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    let mirror = temp_dir.path().join("mirror");
    git_cmd::git_in_dir(
        temp_dir.path(),
        &["clone", "--bare", dep.directory().as_str(), mirror.as_str()],
    )
    .unwrap();
    repo.git(&["submodule", "set-url", "vendor/dep", mirror.as_str()])
        .unwrap();
    repo.add_all_and_commit("chore: fetch dep from its mirror")
        .unwrap();
    fs_err::remove_dir_all(dep.directory()).unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// After a URL change, only the configured mirror has the release commit.
/// A depth-one checkout of the new tip cannot supply it to Cargo.
#[test]
fn git_only_update_uses_the_mirror_when_the_checkout_is_shallow() {
    check_shallow_parent(Mirror::Current);
}

/// A mirror missing the new tip cannot prove ancestry. The caller still
/// opted out of the nested checkout, so no child transfer should run.
#[test]
fn git_only_update_preserves_opt_out_with_a_stale_mirror() {
    check_shallow_parent(Mirror::Stale);
}

#[derive(Clone, Copy)]
enum Mirror {
    Current,
    Stale,
}

fn check_shallow_parent(mirror_state: Mirror) {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    // Both mirrors can restore the parent at the release commit.
    let inner = crate_repo(&temp_dir.path().join("inner"), "inner", "");
    add_submodule(&dep, inner.directory(), "inner");
    dep.add_all_and_commit("add optional inner").unwrap();
    let released = dep.current_commit_hash().unwrap();
    let stale = temp_dir.path().join("stale");
    if matches!(mirror_state, Mirror::Stale) {
        git_cmd::git_in_dir(
            temp_dir.path(),
            &["clone", "--bare", dep.directory().as_str(), stale.as_str()],
        )
        .unwrap();
    }
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"dep\" }");
    add_submodule(&repo, dep.directory(), "dep");
    // Cargo needs the member manifest even when listing files without dependencies.
    let manifest = repo.directory().join("Cargo.toml");
    let app = fs_err::read_to_string(&manifest).unwrap();
    fs_err::write(
        manifest,
        format!("{app}\n[workspace]\nmembers = [\"dep\"]\n"),
    )
    .unwrap();
    fs_err::write(
        repo.directory().join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n\n[[package]]\nname = \"dep\"\nrelease = false\n",
    ).unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    fs_err::write(dep.directory().join("src/lib.rs"), "pub fn updated() {}").unwrap();
    dep.add_all_and_commit("fix: update dep").unwrap();
    let mirror = temp_dir.path().join("mirror");
    fs_err::rename(dep.directory(), &mirror).unwrap();
    // A plain local path would cause Git to ignore --depth.
    let url = url::Url::from_directory_path(&mirror).unwrap();
    repo.git(&["submodule", "deinit", "-f", "dep"]).unwrap();
    fs_err::remove_dir_all(repo.directory().join(".git/modules/dep")).unwrap();
    repo.git(&["submodule", "set-url", "dep", url.as_str()])
        .unwrap();
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "update",
        "--init",
        "--remote",
        "--depth=1",
        "--",
        "dep",
    ])
    .unwrap();
    let checkout = repo.directory().join("dep");
    assert_eq!(
        git_cmd::git_in_dir(&checkout, &["rev-parse", "--is-shallow-repository"]).unwrap(),
        "true"
    );
    assert!(git_cmd::git_in_dir(&checkout, &["cat-file", "-e", &released]).is_err());
    if matches!(mirror_state, Mirror::Stale) {
        let tip = git_cmd::git_in_dir(&checkout, &["rev-parse", "HEAD"]).unwrap();
        assert!(git_cmd::git_in_dir(&stale, &["cat-file", "-e", &tip]).is_err());
        repo.git(&["config", "submodule.dep.url", stale.as_str()])
            .unwrap();
    }
    repo.add_all_and_commit("chore: switch to mirror").unwrap();
    change_app(&repo);

    let trace = temp_dir.path().join("git.trace");
    git_only_update_cmd(&temp_dir, &repo)
        .env("GIT_TRACE", &trace)
        .assert()
        .success();
    assert_patch_version(&repo, "Cargo.toml");
    let calls = fs_err::read_to_string(trace).unwrap();
    assert!(
        calls.contains("submodule update --checkout -- dep"),
        "{calls}"
    );
    assert!(
        !calls.contains("submodule update --checkout -- inner"),
        "{calls}"
    );
}

/// A submodule whose `.gitmodules` section was renamed after the release is
/// the same repository at the same URL: it is still checked out from the
/// working copy once that URL no longer answers.
#[test]
fn git_only_update_reconstructs_submodules_renamed_since() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    repo.git(&[
        "config",
        "-f",
        ".gitmodules",
        "--rename-section",
        "submodule.vendor/dep",
        "submodule.dep",
    ])
    .unwrap();
    repo.add_all_and_commit("chore: rename dep").unwrap();
    fs_err::remove_dir_all(dep.directory()).unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule fetched from the working copy, after its URL moved to a
/// mirror, resolves the relative URLs of its own submodules against the
/// repository the release records, not against the checkout it was cloned
/// from.
#[test]
fn git_only_update_resolves_nested_urls_against_the_released_repository() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let repos = temp_dir.path().join("repos");
    crate_repo(&repos.join("inner"), "inner", "");
    let dep = crate_repo(
        &repos.join("dep"),
        "dep",
        "[dependencies]\ninner = { path = \"inner\" }\n",
    );
    dep.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "add",
        "../inner",
        "inner",
    ])
    .unwrap();
    dep.add_all_and_commit("add inner").unwrap();
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "update",
        "--init",
        "--recursive",
    ])
    .unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    let mirror = temp_dir.path().join("mirrors/dep");
    git_cmd::git_in_dir(
        temp_dir.path(),
        &["clone", "--bare", dep.directory().as_str(), mirror.as_str()],
    )
    .unwrap();
    repo.git(&["submodule", "set-url", "vendor/dep", mirror.as_str()])
        .unwrap();
    repo.add_all_and_commit("chore: fetch dep from its mirror")
        .unwrap();
    fs_err::remove_dir_all(dep.directory()).unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule whose URL the working copy overrides locally with an
/// unrelated repository, its checkout cloned from there, is still fetched
/// from the URL the release records.
#[test]
fn git_only_update_reconstructs_submodules_whose_url_is_overridden() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let old = crate_repo(&temp_dir.path().join("old"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, old.directory(), "vendor/dep");
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    let new = replace_dep_checkout(&temp_dir, &repo, &old);
    repo.git(&[
        "config",
        "submodule.vendor/dep.url",
        new.directory().as_str(),
    ])
    .unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// The checkout of a repository the working copy overrides a submodule's URL
/// with says nothing about the released repository's nested submodules: one
/// the release needs is fetched although the override leaves its namesake
/// uninitialized.
#[test]
fn git_only_update_reconstructs_nested_submodules_under_an_overridden_url() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let inner_dir = temp_dir.path().join("inner");
    crate_repo(&inner_dir, "inner", "");
    let old = crate_repo(
        &temp_dir.path().join("old"),
        "dep",
        "[dependencies]\ninner = { path = \"inner\" }\n",
    );
    add_submodule(&old, &inner_dir, "inner");
    old.add_all_and_commit("add inner").unwrap();
    let new = crate_repo(&temp_dir.path().join("new"), "dep", "");
    add_submodule(&new, &inner_dir, "inner");
    new.add_all_and_commit("add inner").unwrap();

    let repo = git_only_app(temp_dir.path(), "dep = { path = \"vendor/dep\" }");
    add_submodule(&repo, old.directory(), "vendor/dep");
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "update",
        "--init",
        "--recursive",
    ])
    .unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();

    repo.git(&["submodule", "deinit", "-f", "vendor/dep"])
        .unwrap();
    fs_err::remove_dir_all(repo.directory().join(".git/modules/vendor")).unwrap();
    repo.git(&[
        "config",
        "submodule.vendor/dep.url",
        new.directory().as_str(),
    ])
    .unwrap();
    git_cmd::git_in_dir(
        repo.directory(),
        &["clone", "-q", new.directory().as_str(), "vendor/dep"],
    )
    .unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A moved section still owns its opt-out even if another checkout reuses
/// the released path. Explain why the released dependency stays empty.
#[test]
fn git_only_update_explains_a_moved_submodule_opt_out() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "");
    add_submodule(&repo, dep.directory(), "vendor/original");
    release_then_fix(&repo);
    add_submodule(&repo, dep.directory(), "vendor/moved");
    repo.git(&["submodule", "deinit", "-f", "vendor/moved"])
        .unwrap();
    for (from, to) in [
        ("vendor/original", "replacement"),
        ("vendor/moved", "vendor/original"),
    ] {
        repo.git(&[
            "config",
            "-f",
            ".gitmodules",
            "--rename-section",
            &format!("submodule.{from}"),
            &format!("submodule.{to}"),
        ])
        .unwrap();
    }
    repo.add_all_and_commit("fix: move submodule and reuse its path")
        .unwrap();

    let trace = temp_dir.path().join("git.trace");
    let result = git_only_update_cmd(&temp_dir, &repo)
        .env("GIT_TRACE", &trace)
        .env("RELEASE_PLZ_LOG", "release_plz_core=warn")
        .assert()
        .success();
    let calls = fs_err::read_to_string(trace).unwrap();
    assert!(!calls.contains("submodule update --checkout -- vendor/original"));
    let logs = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(logs.contains("skipping release submodule vendor/original at vendor/original: working copy at vendor/moved is uninitialized"), "{logs}");
}

/// Of two submodules of the release with one URL, the one removed since is
/// not mistaken for the other, which the working copy leaves uninitialized:
/// it is still fetched, as the release needs it.
#[test]
fn git_only_update_tells_apart_submodules_sharing_a_url() {
    check_shared_submodule_url("vendor/b");
}

/// Renaming the section cannot transfer its opt-out to a removed sibling.
#[test]
fn git_only_update_reserves_a_renamed_section_with_the_same_path() {
    check_shared_submodule_url("renamed");
}

fn check_shared_submodule_url(section: &str) {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let dir = released_with_member_b(temp_dir.path(), "../vendor/a");
    let repo = Repo::init(&dir);
    add_submodule(&repo, dep.directory(), "vendor/a");
    add_submodule(&repo, dep.directory(), "vendor/b");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add dep twice").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "vendor/a"]).unwrap();
    drop_dependencies_of_b(&dir);
    repo.add_all_and_commit("fix: drop vendor/a").unwrap();
    // As in a fresh clone, which has no trace of the removed submodule, and
    // leaves the other uninitialized.
    repo.git(&["config", "--remove-section", "submodule.vendor/a"])
        .unwrap();
    repo.git(&["submodule", "deinit", "-f", "vendor/b"])
        .unwrap();
    if section != "vendor/b" {
        repo.git(&[
            "config",
            "-f",
            ".gitmodules",
            "--rename-section",
            "submodule.vendor/b",
            &format!("submodule.{section}"),
        ])
        .unwrap();
    }
    fs_err::remove_dir_all(dir.join(".git/modules/vendor")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    let trace = temp_dir.path().join("git.trace");
    git_only_update_cmd(&temp_dir, &repo)
        .env("GIT_TRACE", &trace)
        .assert()
        .success();
    assert_patch_version(&repo, "app/Cargo.toml");
    let calls = fs_err::read_to_string(trace).unwrap();
    assert!(calls.contains("submodule update --checkout -- vendor/a"));
    assert!(!calls.contains("submodule update --checkout -- vendor/b"));
}

/// An index inherited from the working copy no longer lists the dependency.
/// The release worktree must use its own gitlink to restore it for Cargo.
#[test]
fn git_only_update_uses_the_release_index() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let dir = released_with_member_b(temp_dir.path(), "../vendor/dep");
    let repo = Repo::init(&dir);
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "vendor/dep"]).unwrap();
    drop_dependencies_of_b(&dir);
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app and drop dep")
        .unwrap();

    let trace = temp_dir.path().join("git.trace");
    git_only_update_cmd(&temp_dir, &repo)
        .env("GIT_TRACE", &trace)
        .env("GIT_INDEX_FILE", dir.join(".git/index"))
        .assert()
        .success();
    let calls = fs_err::read_to_string(trace).unwrap();
    assert!(
        calls.contains("submodule update --checkout -- vendor/dep"),
        "{calls}"
    );
    repo.git(&["diff", "--cached", "--quiet"]).unwrap();
    assert_patch_version(&repo, "app/Cargo.toml");
}

/// A `.gitmodules` section left behind once its gitlink was removed is not a
/// submodule of the working copy: the release's submodule of that name is
/// fetched as one removed since.
#[test]
fn git_only_update_ignores_sections_without_a_gitlink() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let dir = released_with_member_b(temp_dir.path(), "../vendor/dep");
    let repo = Repo::init(&dir);
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "--cached", "-q", "vendor/dep"]).unwrap();
    fs_err::remove_dir_all(dir.join("vendor/dep")).unwrap();
    drop_dependencies_of_b(&dir);
    repo.add_all_and_commit("fix: drop dep, not its section")
        .unwrap();
    // As in a fresh clone, which has no trace of the removed submodule.
    repo.git(&["config", "--remove-section", "submodule.vendor/dep"])
        .unwrap();
    fs_err::remove_dir_all(dir.join(".git/modules/vendor")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// A relative submodule URL resolved against a remote that is itself a
/// relative path names a repository relative to the working copy, not to the
/// worktree the release is checked out in.
#[test]
fn git_only_update_anchors_urls_relative_to_a_relative_remote() {
    let temp_dir = Utf8TempDir::new().unwrap();
    crate_repo(&temp_dir.path().join("remotes/dep"), "dep", "");
    let dir = released_with_member_b(temp_dir.path(), "../vendor/dep");
    let repo = Repo::init(&dir);
    repo.git(&["remote", "add", "origin", "../remotes/project"])
        .unwrap();
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "add",
        "../dep",
        "vendor/dep",
    ])
    .unwrap();
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "vendor/dep"]).unwrap();
    drop_dependencies_of_b(&dir);
    repo.add_all_and_commit("fix: drop dep").unwrap();
    // As in a fresh clone, which has no trace of the removed submodule.
    repo.git(&["config", "--remove-section", "submodule.vendor/dep"])
        .unwrap();
    fs_err::remove_dir_all(dir.join(".git/modules/vendor")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// Git reports the URL an `insteadOf` rule rewrote a submodule URL to, which
/// can carry a token of its own: the warning about an unreachable submodule
/// withholds it.
#[test]
fn git_only_update_withholds_urls_rewritten_by_git() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let extra_dir = temp_dir.path().join("extra");
    crate_repo(&extra_dir, "extra", "");
    let dir = released_with_member_b(temp_dir.path(), "../vendor/dep");
    let repo = Repo::init(&dir);
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    add_submodule(&repo, &extra_dir, "extra");
    repo.git(&[
        "submodule",
        "set-url",
        "extra",
        "https://alias.invalid/extra",
    ])
    .unwrap();
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add submodules").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "extra"]).unwrap();
    repo.add_all_and_commit("chore: remove extra").unwrap();
    // As in a fresh clone, which has no trace of the removed submodule.
    repo.git(&["config", "--remove-section", "submodule.extra"])
        .unwrap();
    fs_err::remove_dir_all(dir.join(".git/modules/extra")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    let output = release_plz_cmd(&temp_dir.path().join("target"))
        .current_dir(repo.directory())
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .env(
            "GIT_CONFIG_KEY_1",
            "url.https://host.invalid/PATHSECRET/.insteadOf",
        )
        .env("GIT_CONFIG_VALUE_1", "https://alias.invalid/")
        .env("GIT_ALLOW_PROTOCOL", "file:https")
        .env("LC_ALL", "C")
        .env("RELEASE_PLZ_LOG", "release_plz_core=warn")
        .arg("update")
        .assert()
        .success()
        .get_output()
        .clone();
    let logs = String::from_utf8(output.stderr).unwrap();
    assert!(logs.contains("cannot check out submodule extra"), "{logs}");
    // Transport refusal would never exercise the rewritten URL in Git's error.
    assert!(!logs.contains("transport 'https' not allowed"), "{logs}");
    assert!(logs.contains("<submodule URL>"), "{logs}");
    assert!(!logs.contains("PATHSECRET"), "{logs}");
}

fn release_with_unresolvable_url(repo: &Repo, dep: &Repo) {
    add_submodule(repo, dep.directory(), "dep");
    repo.git(&[
        "config",
        "-f",
        ".gitmodules",
        "submodule.dep.url",
        &format!("{}dep", "../".repeat(64)),
    ])
    .unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();
}

/// An unusable relative URL of a removed submodule only warrants a warning.
#[test]
fn git_only_update_tolerates_unresolvable_url_of_removed_submodule() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "");
    release_with_unresolvable_url(&repo, &dep);
    repo.git(&["rm", "dep"]).unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// An uninitialized submodule with an unusable URL is optional even in `all`.
#[test]
fn git_only_update_warns_on_unresolvable_uninitialized_submodule() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "");
    fs_err::write(
        repo.directory().join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n\
         git_only_submodules = \"all\"\n",
    )
    .unwrap();
    release_with_unresolvable_url(&repo, &dep);
    repo.git(&["submodule", "deinit", "-f", "dep"]).unwrap();
    change_app(&repo);

    let output = git_only_update_cmd(&temp_dir, &repo)
        .env("RELEASE_PLZ_LOG", "release_plz_core=warn")
        .assert()
        .success();
    let logs = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        logs.contains("cannot resolve release URL of submodule dep"),
        "{logs}"
    );
    assert_patch_version(&repo, "Cargo.toml");
}

/// A mirror can provide the recorded commit even if the old URL is unusable.
#[test]
fn git_only_update_uses_a_mirror_for_an_unresolvable_url() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let repo = git_only_app(temp_dir.path(), "dep = { path = \"dep\" }");
    release_with_unresolvable_url(&repo, &dep);
    repo.git(&["submodule", "set-url", "dep", dep.directory().as_str()])
        .unwrap();
    change_app(&repo);

    assert_git_only_patch_release(&temp_dir, &repo);
}

/// A submodule removed after the release that nothing needs is optional all
/// the way down: one whose own submodule's URL cannot be resolved only warns.
#[test]
fn git_only_update_tolerates_unresolvable_nested_urls_of_removed_submodules() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let extra_dir = temp_dir.path().join("extra");
    let extra = crate_repo(&extra_dir, "extra", "");
    // Climbs above the root of the URL `extra` is fetched from.
    let unresolvable = format!("{}inner", "../".repeat(64));
    fs_err::write(
        extra_dir.join(".gitmodules"),
        format!("[submodule \"inner\"]\n\tpath = inner\n\turl = {unresolvable}\n"),
    )
    .unwrap();
    let head = extra.git(&["rev-parse", "HEAD"]).unwrap();
    // An uninitialized submodule's directory, which keeps its gitlink staged.
    fs_err::create_dir(extra_dir.join("inner")).unwrap();
    extra
        .git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},inner", head.trim()),
        ])
        .unwrap();
    extra.add_all_and_commit("add inner").unwrap();
    let dir = released_with_member_b(temp_dir.path(), "../vendor/dep");
    let repo = Repo::init(&dir);
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    add_submodule(&repo, dep.directory(), "vendor/dep");
    add_submodule(&repo, &extra_dir, "extra");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add submodules").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    repo.git(&["rm", "extra"]).unwrap();
    repo.add_all_and_commit("chore: remove extra").unwrap();
    // As in a fresh clone, which has no trace of the removed submodule.
    repo.git(&["config", "--remove-section", "submodule.extra"])
        .unwrap();
    fs_err::remove_dir_all(dir.join(".git/modules/extra")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// With `git_only_submodules = "all"`, a submodule the working copy declares
/// but leaves uninitialized, which only the released manifest needs, is
/// checked out in the release.
#[test]
fn git_only_update_with_all_submodules_reconstructs_uninitialized_ones() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
    let dir = released_with_member_b(temp_dir.path(), "../vendor/dep");
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n\
         git_only_submodules = \"all\"\n",
    )
    .unwrap();
    let repo = Repo::init(&dir);
    add_submodule(&repo, dep.directory(), "vendor/dep");
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add dep").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();

    drop_dependencies_of_b(&dir);
    repo.add_all_and_commit("fix: b no longer needs dep")
        .unwrap();
    // Still declared, no longer initialized.
    repo.git(&["submodule", "deinit", "-f", "vendor/dep"])
        .unwrap();
    fs_err::remove_dir_all(dir.join(".git/modules/vendor")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    assert_git_only_patch_release_of(&temp_dir, &repo, "app/Cargo.toml");
}

/// The release needs a nested dependency reachable only through a rewrite
/// scoped to the invoking checkout. Its detached worktree has a different gitdir.
#[test]
fn git_only_update_all_uses_the_invoking_checkouts_nested_mirror() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let inner = crate_repo(&temp_dir.path().join("mirror"), "dep", "");
    let parent = crate_repo(&temp_dir.path().join("parent"), "parent", "");
    add_submodule(&parent, inner.directory(), "inner");
    let recorded = url::Url::from_directory_path(temp_dir.path().join("missing")).unwrap();
    parent
        .git(&["submodule", "set-url", "inner", recorded.as_str()])
        .unwrap();
    parent.add_all_and_commit("add inner").unwrap();

    let dir = released_with_member_b(temp_dir.path(), "../vendor/parent/inner");
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n\
         git_only_submodules = \"all\"\n",
    )
    .unwrap();
    let repo = Repo::init(&dir);
    add_submodule(&repo, parent.directory(), "vendor/parent");
    let checkout = dir.join("vendor/parent");
    git_cmd::git_in_dir(
        &checkout,
        &["clone", "-q", inner.directory().as_str(), "inner"],
    )
    .unwrap();
    generate_lockfile(&dir);
    repo.add_all_and_commit("chore: add parent").unwrap();
    repo.tag_lightweight("app-v0.1.0").unwrap();
    repo.tag_lightweight("b-v0.1.0").unwrap();
    drop_dependencies_of_b(&dir);
    fs_err::remove_dir_all(checkout.join("inner")).unwrap();
    fs_err::create_dir(checkout.join("inner")).unwrap();
    fs_err::write(dir.join("app/src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();

    let rules = temp_dir.path().join("mirror.config");
    let mirror = url::Url::from_directory_path(inner.directory()).unwrap();
    fs_err::write(
        &rules,
        format!(
            "[url \"{mirror}\"]\ninsteadOf = {recorded}\ninsteadOf = file:///another-source/\n"
        ),
    )
    .unwrap();
    repo.git(&[
        "config",
        "includeIf.gitdir:**/project/.git.path",
        rules.as_str(),
    ])
    .unwrap();
    assert_eq!(
        repo.git(&["ls-remote", "--get-url", recorded.as_str()])
            .unwrap(),
        mirror.as_str()
    );
    let result = git_only_update_cmd(&temp_dir, &repo)
        .env("RELEASE_PLZ_LOG", "release_plz_core=debug")
        .assert()
        .success();
    let logs = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(logs.contains("checking out submodule inner"), "{logs}");
    assert!(!logs.contains("cannot check out submodule inner"), "{logs}");
    assert_patch_version(&repo, "app/Cargo.toml");
}

/// Only `all` tries an uninitialized child of an initialized submodule.
/// With `none`, even the parent must be left alone.
#[test]
fn git_only_update_applies_submodule_strategy_at_every_level() {
    for (strategy, parent, child) in [
        ("none", false, false),
        ("initialized", true, false),
        ("all", true, true),
    ] {
        let temp_dir = Utf8TempDir::new().unwrap();
        let inner = crate_repo(&temp_dir.path().join("inner"), "inner", "");
        let dep = crate_repo(&temp_dir.path().join("dep"), "dep", "");
        add_submodule(&dep, inner.directory(), "inner");
        dep.add_all_and_commit("add inner").unwrap();
        let repo = git_only_app(temp_dir.path(), "");
        fs_err::write(
            repo.directory().join("release-plz.toml"),
            format!(
                "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n\
                 git_only_submodules = \"{strategy}\"\n"
            ),
        )
        .unwrap();
        add_submodule(&repo, dep.directory(), "vendor/dep");
        release_then_fix(&repo);

        assert!(!repo.directory().join("vendor/dep/inner/.git").exists());
        let output = git_only_update_cmd(&temp_dir, &repo)
            .env("RELEASE_PLZ_LOG", "release_plz_core=debug")
            .assert()
            .success();
        let logs = String::from_utf8_lossy(&output.get_output().stderr);
        assert_eq!(
            logs.contains("checking out submodule vendor/dep"),
            parent,
            "{strategy}: {logs}"
        );
        assert_eq!(
            logs.contains("checking out submodule inner"),
            child,
            "{strategy}: {logs}"
        );
        assert!(
            !logs.contains("cannot check out submodule inner"),
            "{strategy}: {logs}"
        );
        assert_patch_version(&repo, "Cargo.toml");
    }
}

/// A `git_only` workspace in `<parent>/project` with members `app` and `b`,
/// `b` depending on the crate at `dependency`, and `vendor` excluded.
fn released_with_member_b(parent: &Utf8Path, dependency: &str) -> Utf8PathBuf {
    let dir = parent.join("project");
    for (member, dependencies) in [
        ("app", String::new()),
        ("b", format!("dep = {{ path = \"{dependency}\" }}")),
    ] {
        fs_err::create_dir_all(dir.join(member).join("src")).unwrap();
        fs_err::write(
            dir.join(member).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{member}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n\n[dependencies]\n{dependencies}\n"
            ),
        )
        .unwrap();
        fs_err::write(dir.join(member).join("src/lib.rs"), "// Initial release\n").unwrap();
    }
    fs_err::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"b\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    dir
}

/// Member `b` of [`released_with_member_b`] no longer depends on anything.
fn drop_dependencies_of_b(dir: &Utf8Path) {
    fs_err::write(
        dir.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    )
    .unwrap();
    generate_lockfile(dir);
}

/// Git configuration for the submodules of these tests, whose URLs are local
/// paths that git refuses to clone by default.
const ALLOW_FILE: [&str; 2] = ["-c", "protocol.file.allow=always"];

/// Clone a distinct history so neither the checkout nor its mirror can supply the release.
fn replace_dep_checkout(temp_dir: &Utf8TempDir, repo: &Repo, old: &Repo) -> Repo {
    let new = crate_repo(
        &temp_dir.path().join("new"),
        "dep",
        "description = \"replacement\"",
    );
    repo.git(&["submodule", "deinit", "-f", "vendor/dep"])
        .unwrap();
    fs_err::remove_dir_all(repo.directory().join(".git/modules/vendor")).unwrap();
    git_cmd::git_in_dir(
        repo.directory(),
        &["clone", "-q", new.directory().as_str(), "vendor/dep"],
    )
    .unwrap();
    let checkout = repo.directory().join("vendor/dep");
    let released = old.current_commit_hash().unwrap();
    let replacement = new.current_commit_hash().unwrap();
    assert_ne!(released, replacement);
    for path in [new.directory(), checkout.as_path()] {
        assert_eq!(
            git_cmd::git_in_dir(path, &["rev-parse", "HEAD"]).unwrap(),
            replacement
        );
        assert!(
            git_cmd::git_in_dir(path, &["cat-file", "-e", &released]).is_err(),
            "{path} retained {released}"
        );
    }
    new
}

/// Crate `name` in its own repository at `dir`, with `manifest` appended to
/// its `Cargo.toml`.
fn crate_repo(dir: &Utf8Path, name: &str, manifest: &str) -> Repo {
    fs_err::create_dir_all(dir.join("src")).unwrap();
    fs_err::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2024\"\n{manifest}"
        ),
    )
    .unwrap();
    fs_err::write(dir.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    Repo::init(dir)
}

/// A `git_only` project in `<parent>/project` whose package `app` has the
/// given `dependencies`.
fn git_only_app(parent: &Utf8Path, dependencies: &str) -> Repo {
    let dir = parent.join("project");
    fs_err::create_dir_all(dir.join("src")).unwrap();
    fs_err::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [dependencies]\n{dependencies}\n"
        ),
    )
    .unwrap();
    fs_err::write(dir.join("src/lib.rs"), "// Initial release\n").unwrap();
    fs_err::write(
        dir.join("release-plz.toml"),
        "[workspace]\ngit_only = true\npublish = false\nsemver_check = false\n",
    )
    .unwrap();
    Repo::init(&dir)
}

fn add_submodule(repo: &Repo, url: &Utf8Path, path: &str) {
    repo.git(&[
        ALLOW_FILE[0],
        ALLOW_FILE[1],
        "submodule",
        "add",
        url.as_str(),
        path,
    ])
    .unwrap();
}

/// Tag the project as released at 0.1.0, then commit a fix to `app`.
fn release_then_fix(repo: &Repo) {
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: add dependencies").unwrap();
    repo.tag_lightweight("v0.1.0").unwrap();
    change_app(repo);
}

fn change_app(repo: &Repo) {
    fs_err::write(repo.directory().join("src/lib.rs"), "// Fixed\n").unwrap();
    repo.add_all_and_commit("fix: update app").unwrap();
}

/// `release-plz update` bumps `app` to 0.1.1.
fn assert_git_only_patch_release(temp_dir: &Utf8TempDir, repo: &Repo) {
    assert_git_only_patch_release_of(temp_dir, repo, "Cargo.toml");
}

/// `release-plz update` bumps the package of `manifest` to 0.1.1.
fn assert_git_only_patch_release_of(temp_dir: &Utf8TempDir, repo: &Repo, manifest: &str) {
    git_only_update_cmd(temp_dir, repo).assert().success();
    assert_patch_version(repo, manifest);
}

fn git_only_update_cmd(temp_dir: &Utf8TempDir, repo: &Repo) -> assert_cmd::Command {
    let mut cmd = release_plz_cmd(&temp_dir.path().join("target"));
    cmd.current_dir(repo.directory())
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .arg("update");
    cmd
}

fn assert_patch_version(repo: &Repo, manifest: &str) {
    let manifest = fs_err::read_to_string(repo.directory().join(manifest)).unwrap();
    assert!(manifest.contains("version = \"0.1.1\""), "{manifest}");
}

/// Creates a workspace with [`init_workspace`] whose packages are already tagged
/// as released at their current version, and whose `origin` remote is on GitHub.
fn released_workspace(
    packages: &[(&str, &str)],
    workspace_package_toml: &str,
    release_plz_toml: &str,
) -> (Utf8TempDir, Repo) {
    let (temp_dir, repo) = init_workspace(packages, workspace_package_toml, release_plz_toml);
    repo.git(&["remote", "add", "origin", "https://github.com/test/project"])
        .unwrap();
    for package in locked_metadata(repo.directory()).workspace_packages() {
        repo.tag_lightweight(&format!("{}-v{}", package.name, package.version))
            .unwrap();
    }
    (temp_dir, repo)
}

/// Changes the workspace version in the root `Cargo.toml` of `repo` from `from`
/// to `to`, and commits the change.
fn set_workspace_version(repo: &Repo, from: &str, to: &str) {
    let path = repo.directory().join("Cargo.toml");
    let manifest = fs_err::read_to_string(&path).unwrap();
    fs_err::write(path, manifest.replace(from, to)).unwrap();
    generate_lockfile(repo.directory());
    repo.add_all_and_commit("chore: bump workspace version")
        .unwrap();
}

/// Creates a `project` workspace with its git repository and a matching `registry`
/// workspace, which models the published versions.
///
/// `packages` maps each package name to the manifest lines appended after
/// `[package] name/edition`, and `workspace_package_toml` is appended to the root
/// `Cargo.toml`.
fn init_workspace(
    packages: &[(&str, &str)],
    workspace_package_toml: &str,
    release_plz_toml: &str,
) -> (Utf8TempDir, Repo) {
    let temp_dir = Utf8TempDir::new().unwrap();
    let project_dir = temp_dir.path().join("project");
    let registry_dir = temp_dir.path().join("registry");
    let members: Vec<_> = packages.iter().map(|(name, _)| name).collect();
    for dir in [&project_dir, &registry_dir] {
        fs_err::create_dir(dir).unwrap();
        fs_err::write(
            dir.join("Cargo.toml"),
            format!(
                "[workspace]\nmembers = {members:?}\nresolver = \"3\"\n{workspace_package_toml}"
            ),
        )
        .unwrap();
        for (name, manifest) in packages {
            let package_dir = dir.join(name);
            fs_err::create_dir_all(package_dir.join("src")).unwrap();
            fs_err::write(
                package_dir.join("Cargo.toml"),
                format!("[package]\nname = {name:?}\nedition = \"2024\"\n{manifest}"),
            )
            .unwrap();
            fs_err::write(package_dir.join("src/lib.rs"), "// Initial release\n").unwrap();
        }
        generate_lockfile(dir);
    }
    fs_err::write(project_dir.join("release-plz.toml"), release_plz_toml).unwrap();
    let repo = Repo::init(&project_dir);
    (temp_dir, repo)
}

fn generate_lockfile(dir: &Utf8Path) {
    cargo_cmd()
        .current_dir(dir)
        .args(["generate-lockfile", "--offline"])
        .assert()
        .success();
}

/// Commit `commit_message` with a change to the Rust source of package `name`.
/// The source contains the message, so commits with distinct messages always
/// change it, even for the same package.
fn change_package(repo: &Repo, name: &str, commit_message: &str) {
    fs_err::write(
        repo.directory().join(name).join("src/lib.rs"),
        format!("// {commit_message}\n"),
    )
    .unwrap();
    repo.add_all_and_commit(commit_message).unwrap();
}

fn run_workspace_update(temp_dir: &Utf8TempDir, repo: &Repo, repo_url: Option<&str>) -> String {
    let mut cmd = workspace_update_command(temp_dir, repo);
    if let Some(url) = repo_url {
        cmd.args(["--repo-url", url]);
    }
    let output = cmd.assert().success().get_output().stdout.clone();
    String::from_utf8(output).unwrap()
}

/// Run [`workspace_update_command`] and return its debug logs.
fn run_workspace_update_with_logs(temp_dir: &Utf8TempDir, repo: &Repo) -> String {
    let output = workspace_update_command(temp_dir, repo)
        .env("RELEASE_PLZ_LOG", "release_plz_core=debug")
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    String::from_utf8(output).unwrap()
}

/// `release-plz update` for a workspace created by [`init_workspace`].
fn workspace_update_command(temp_dir: &Utf8TempDir, repo: &Repo) -> assert_cmd::Command {
    let mut cmd = release_plz_cmd(&temp_dir.path().join("target"));
    cmd.current_dir(repo.directory())
        .args(["update", "--registry-manifest-path"])
        .arg(temp_dir.path().join("registry/Cargo.toml"))
        // The fixtures resolve only local or patched packages, so cargo never needs the network.
        .env("CARGO_NET_OFFLINE", "true");
    cmd
}
