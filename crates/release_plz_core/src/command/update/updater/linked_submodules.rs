//! Submodules whose files a package links to.
//!
//! Cargo packages the contents behind a symlink. When these are in a submodule,
//! Git records a change to them only as a move of the submodule's commit, at a
//! path outside the package, and `git checkout` leaves the submodule itself at
//! the commit it had.

use std::collections::HashSet;

use anyhow::Context as _;
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use git_cmd::{Repo, git_in_dir};

use crate::{
    fs_utils,
    package_compare::{PackageFiles, are_files_equal, is_generated_package_file},
};

/// The submodules a package links to at the branch tip. Links into a submodule
/// nested in one of these are not followed.
pub(super) struct LinkedSubmodules<'a> {
    repository: &'a Repo,
    /// Canonical, as the targets of the links compare with it.
    directory: Utf8PathBuf,
    /// Paths relative to the repository, as Git reports them.
    paths: Vec<Utf8PathBuf>,
}

impl<'a> LinkedSubmodules<'a> {
    /// Find the submodules that `package_path`, in the current checkout of
    /// `repository`, links to.
    pub(super) fn new(repository: &'a Repo, package_path: &Utf8Path) -> anyhow::Result<Self> {
        let directory = fs_utils::canonicalize_utf8(repository.directory())?;
        let mut linked = Self {
            repository,
            directory,
            paths: vec![],
        };
        // Listing the packaged files is slow: most repositories need not pay for it.
        if !repository.directory().join(".gitmodules").try_exists()? {
            return Ok(linked);
        }
        let package = fs_utils::canonicalize_utf8(package_path)?;
        let submodules: Vec<_> = submodule_paths(repository)?
            .into_iter()
            // The files of a package inside a submodule are not links into it.
            // A package whose manifest links into one is there too: its path is
            // that of the resolved manifest. So no linked file is a manifest,
            // which Cargo rewrites when it publishes.
            .filter(|path| !package.starts_with(linked.directory.join(path)))
            .collect();
        if submodules.is_empty() {
            return Ok(linked);
        }
        let targets: Vec<_> = PackageFiles::default()
            .get(package_path)?
            .iter()
            // Cargo also lists files it generates, which do not exist here.
            .filter_map(|file| fs_utils::canonicalize_utf8(&package_path.join(file)).ok())
            .collect();
        linked.paths = submodules
            .into_iter()
            .filter(|path| {
                let submodule = linked.directory.join(path);
                targets.iter().any(|target| target.starts_with(&submodule))
            })
            .collect();
        Ok(linked)
    }

    /// Absolute paths, for path-limited Git commands.
    pub(super) fn absolute_paths(&self) -> Vec<Utf8PathBuf> {
        let root = self.repository.directory();
        self.paths.iter().map(|path| root.join(path)).collect()
    }

    /// Move the submodules to the commits the current checkout records.
    pub(super) fn follow_checkout(&self) -> anyhow::Result<()> {
        for path in &self.paths {
            // A commit from before the submodule was added has nothing to check out.
            let Some(recorded) = self.recorded_commit("HEAD", path) else {
                continue;
            };
            let submodule = self.repository.directory().join(path);
            if git_in_dir(&submodule, &["rev-parse", "HEAD"])? == recorded {
                continue;
            }
            // Unlike a checkout in the submodule, this fetches a missing commit.
            self.repository
                .git(&[
                    "submodule",
                    "update",
                    "--quiet",
                    "--checkout",
                    "--",
                    path.as_str(),
                ])
                .with_context(|| format!("cannot check out submodule {path} at {recorded}"))?;
            // Git skips an inactive submodule and still succeeds.
            anyhow::ensure!(
                git_in_dir(&submodule, &["rev-parse", "HEAD"])? == recorded,
                "submodule {path} is not at {recorded}, the commit to compare: check that it is active"
            );
        }
        Ok(())
    }

    /// Whether the linked files of two packages with the same `files` have the
    /// same contents.
    pub(super) fn are_files_equal(
        &self,
        package: &Utf8Path,
        released: &Utf8Path,
        files: &[Utf8PathBuf],
    ) -> anyhow::Result<bool> {
        if self.paths.is_empty() {
            return Ok(true);
        }
        for file in files {
            if is_generated_package_file(file.as_str()) {
                continue;
            }
            let released = released.join(file);
            // The submodules of a git-only release can be left empty on request.
            if !released.exists() || !self.contains_target_of(&package.join(file)) {
                continue;
            }
            if !are_files_equal(&package.join(file), &released)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn contains_target_of(&self, file: &Utf8Path) -> bool {
        fs_utils::canonicalize_utf8(file).is_ok_and(|target| {
            self.paths
                .iter()
                .any(|path| target.starts_with(self.directory.join(path)))
        })
    }

    /// Add to `changed_files`, those of the checked-out commit, the files that
    /// differ in each submodule the commit moves, and those of `package_files`
    /// that a changed link of the submodule leads to.
    pub(super) fn add_changed_files(
        &self,
        changed_files: &mut HashSet<Utf8PathBuf>,
        package_files: &HashSet<Utf8PathBuf>,
    ) -> anyhow::Result<()> {
        for path in &self.paths {
            if !changed_files.contains(path) {
                continue;
            }
            let Some(new) = self.recorded_commit("HEAD", path) else {
                continue;
            };
            let submodule = self.repository.directory().join(path);
            let old = self.recorded_commit("HEAD^", path);
            if let Some(old) = &old {
                fetch_missing_commit(&submodule, old)
                    .with_context(|| format!("cannot fetch commit {old} of submodule {path}"))?;
            }
            let args = match &old {
                Some(old) => vec!["diff", "--name-only", "-z", old, &new],
                None => vec!["ls-tree", "-r", "--name-only", "-z", &new],
            };
            let files = git_in_dir(&submodule, &args)?;
            for file in files.split_terminator('\0').map(|file| path.join(file)) {
                // The package lists the files behind its links, not the links on
                // the way to them.
                if let Some(target) = self.link_target(&file) {
                    changed_files.extend(
                        package_files
                            .iter()
                            .filter(|packaged| packaged.starts_with(&target))
                            .cloned(),
                    );
                }
                changed_files.insert(file);
            }
        }
        Ok(())
    }

    /// The file or directory of the repository the link at `path` leads to, if
    /// `path` is a link in the current checkout.
    fn link_target(&self, path: &Utf8Path) -> Option<Utf8PathBuf> {
        let link = self.directory.join(path);
        if !link.is_symlink() {
            return None;
        }
        let target = fs_utils::canonicalize_utf8(&link).ok()?;
        Some(target.strip_prefix(&self.directory).ok()?.to_path_buf())
    }

    /// The commit of the submodule at `path` that `revision` records, if any:
    /// the path can be an ordinary file or directory there.
    fn recorded_commit(&self, revision: &str, path: &Utf8Path) -> Option<String> {
        let entry = self
            .repository
            .git(&[
                "ls-tree",
                "--full-tree",
                "-z",
                revision,
                "--",
                path.as_str(),
            ])
            .ok()?;
        // The entry is `<mode> <type> <id>\t<path>`.
        let commit = entry.strip_prefix("160000 commit ")?.split_once('\t')?.0;
        Some(commit.to_owned())
    }
}

/// Fetch `commit` unless `submodule` has it, as a shallow one may not.
fn fetch_missing_commit(submodule: &Utf8Path, commit: &str) -> anyhow::Result<()> {
    if git_in_dir(submodule, &["cat-file", "-e", commit]).is_ok() {
        return Ok(());
    }
    let remotes = git_in_dir(submodule, &["remote"])?;
    let remote = remotes
        .lines()
        .find(|remote| *remote == "origin")
        .or_else(|| remotes.lines().next())
        .context("the submodule has no remote")?;
    git_in_dir(submodule, &["fetch", "--quiet", remote, commit])?;
    Ok(())
}

/// The paths of the submodules the current checkout records.
fn submodule_paths(repository: &Repo) -> anyhow::Result<Vec<Utf8PathBuf>> {
    let entries = repository.git(&["ls-files", "--stage", "-z"])?;
    // Each entry is `<mode> <id> <stage>\t<path>`, NUL-terminated.
    Ok(entries
        .split_terminator('\0')
        .filter(|entry| entry.starts_with("160000 "))
        .filter_map(|entry| Some(Utf8PathBuf::from(entry.split_once('\t')?.1)))
        .collect())
}
