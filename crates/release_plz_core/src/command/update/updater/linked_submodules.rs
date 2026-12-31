//! Submodules whose files a package links to.
//!
//! Cargo packages the contents behind a symlink. When these are in a submodule,
//! Git records a change to them only as a move of the submodule's commit, at a
//! path outside the package, and `git checkout` leaves the submodule itself at
//! the commit it had.

use std::collections::HashSet;

use anyhow::Context as _;
use cargo_metadata::camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use git_cmd::{Repo, git_in_dir};

use crate::{
    fs_utils,
    package_compare::{PackageFiles, are_files_equal, is_generated_package_file},
    submodules,
};

/// The submodules a package links to at the branch tip. Links into a submodule
/// nested in one of these are not followed.
pub(super) struct LinkedSubmodules<'a> {
    repository: &'a Repo,
    /// Canonical, as the targets of the links compare with it.
    directory: Utf8PathBuf,
    /// The directory of the package, canonical too.
    package: Utf8PathBuf,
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
            package: fs_utils::canonicalize_utf8(package_path)?,
            paths: vec![],
        };
        // Listing the packaged files is slow: most repositories need not pay for it.
        if !repository.directory().join(".gitmodules").try_exists()? {
            return Ok(linked);
        }
        let submodules: Vec<_> = submodule_paths(repository)?
            .into_iter()
            // The files of a package inside a submodule are not links into it.
            // A package whose manifest links into one is there too: its path is
            // that of the resolved manifest. So no linked file is a manifest,
            // which Cargo rewrites when it publishes.
            .filter(|path| !linked.package.starts_with(linked.directory.join(path)))
            .collect();
        if submodules.is_empty() {
            return Ok(linked);
        }
        let sources: Vec<_> = PackageFiles::default()
            .get(package_path)?
            .iter()
            .flat_map(|file| linked.sources(file))
            .collect();
        linked.paths = submodules
            .into_iter()
            .filter(|path| sources.iter().any(|source| source.starts_with(path)))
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
            submodules::fetch_from_remote(
                self.repository.directory(),
                &submodule,
                &[
                    "submodule",
                    "update",
                    "--quiet",
                    "--checkout",
                    "--",
                    path.as_str(),
                ],
            )
            .with_context(|| format!("cannot check out submodule {path} at {recorded}"))?;
            // Git skips an inactive submodule and still succeeds.
            anyhow::ensure!(
                git_in_dir(&submodule, &["rev-parse", "HEAD"])? == recorded,
                "submodule {path} is not at {recorded}, the commit to compare: check that it is active"
            );
        }
        Ok(())
    }

    /// Whether the linked files among `files` have the same contents in the
    /// package and in the `released` one, which has the same `files`.
    pub(super) fn are_files_equal(
        &self,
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
            if !released.exists() || !self.contain_any(&self.sources(file)) {
                continue;
            }
            if !are_files_equal(&self.package.join(file), &released)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Add to `package_files` the links that lead from the packaged `files` to
    /// their contents through a submodule: a change to one changes the package.
    pub(super) fn add_links(
        &self,
        files: &[Utf8PathBuf],
        package_files: &mut HashSet<Utf8PathBuf>,
    ) {
        if self.paths.is_empty() {
            return;
        }
        for file in files {
            let sources = self.sources(file);
            if self.contain_any(&sources) {
                package_files.extend(sources);
            }
        }
    }

    fn contain_any(&self, sources: &[Utf8PathBuf]) -> bool {
        sources
            .iter()
            .any(|source| self.paths.iter().any(|path| source.starts_with(path)))
    }

    /// Where the contents of the packaged `file` come from in the current
    /// checkout: each link on the way to them, and the file that holds them.
    /// The paths are relative to the repository. Those outside it are left out.
    fn sources(&self, file: &Utf8Path) -> Vec<Utf8PathBuf> {
        // Cargo also lists files it generates, which do not exist here. A cycle
        // of links, which the walk below would never leave, fails here too.
        if fs_utils::canonicalize_utf8(&self.package.join(file)).is_err() {
            return vec![];
        }
        let mut visited = vec![];
        // `resolved` has no link in it, so its parent is that of the directory.
        let mut resolved = self.package.clone();
        let mut rest = file.to_path_buf();
        loop {
            let mut components = rest.components();
            let Some(component) = components.next() else {
                break;
            };
            let remaining = components.as_path().to_path_buf();
            match component {
                Utf8Component::CurDir => {}
                Utf8Component::ParentDir => {
                    resolved.pop();
                }
                Utf8Component::Prefix(_) | Utf8Component::RootDir | Utf8Component::Normal(_) => {
                    resolved.push(component);
                }
            }
            rest = match resolved.read_link_utf8() {
                Ok(target) => {
                    visited.push(resolved.clone());
                    resolved.pop();
                    target.join(remaining)
                }
                Err(_) => remaining,
            };
        }
        visited.push(resolved);
        visited
            .iter()
            .filter_map(|path| Some(path.strip_prefix(&self.directory).ok()?.to_path_buf()))
            .collect()
    }

    /// Add to `changed_files`, those of the checked-out commit, the files that
    /// differ in each submodule the commit moves.
    pub(super) fn add_changed_files(
        &self,
        changed_files: &mut HashSet<Utf8PathBuf>,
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
            changed_files.extend(files.split_terminator('\0').map(|file| path.join(file)));
        }
        Ok(())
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
    submodules::fetch_from_remote(submodule, submodule, &["fetch", "--quiet", remote, commit])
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
