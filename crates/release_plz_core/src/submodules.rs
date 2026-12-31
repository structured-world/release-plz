//! Submodules of a release reconstructed in a worktree, where git leaves every
//! submodule directory empty.

use std::collections::BTreeMap;
use std::process::Command;

use anyhow::Context;
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use tracing::{debug, warn};

/// Which submodules to check out when reconstructing a git-only release.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SubmoduleCheckout {
    /// Leave all submodule directories empty.
    None,
    /// Restore initialized submodules and try removed or relocated sources.
    #[default]
    Initialized,
    /// Also try uninitialized submodules at every level.
    All,
}

/// A submodule as a `.gitmodules` file declares it, keyed by its name.
struct Declared {
    path: String,
    commit: String,
    url: Option<String>,
}

/// Where a submodule of the release can be fetched from.
enum Source {
    /// The working copy's checkout of the same repository: its history is
    /// already there, so nothing is fetched over the network.
    WorkingCopy {
        path: Utf8PathBuf,
        verify_history: bool,
    },
    /// A repository URL.
    Url(String),
    /// Report this failure only if the earlier sources could not supply the commit.
    Unresolved(anyhow::Error),
}

impl Source {
    fn describe(&self) -> &'static str {
        match self {
            Self::WorkingCopy { .. } => "the working copy",
            Self::Url(_) | Self::Unresolved(_) => "its URL",
        }
    }
}

/// A submodule of the release to check out.
struct Selected<'a> {
    name: &'a str,
    path: &'a str,
    commit: &'a str,
    /// Tried in order until one has the commit the release records.
    sources: Vec<Source>,
    /// Resolve nested relative URLs against the recorded location even if
    /// the checkout came from a mirror.
    released_url: Option<String>,
}

/// Check out in `release`, a worktree of a release commit, the submodules the
/// working copy at `working_copy` reads, at the commits the release records.
///
/// Submodules are matched by name, so one moved since the release is found,
/// and one renamed since by its URL or path. Those checked out in the working
/// copy are required, and fetched from that checkout first. Those the working
/// copy no longer declares, or now fetches from another URL (from its
/// checkout first, in case that is a mirror), are tried, as only the release
/// knows whether it needs them: failing to fetch one only warns, since a
/// release that needs it fails later with Cargo's error anyway. Those the
/// working copy leaves uninitialized stay so unless `All` is set. Nested submodules
/// follow the same rules against the working copy's checkout of the same
/// repository. A mirror preserves that choice when the checked-out branch
/// shares history with the release. With incomplete history, respect opt-outs
/// without using unverified nested sources. No git configuration is written.
pub(crate) fn check_out(
    release: &Utf8Path,
    working_copy: &Utf8Path,
    mode: SubmoduleCheckout,
) -> anyhow::Result<()> {
    if mode == SubmoduleCheckout::None || !release.join(".gitmodules").try_exists()? {
        return Ok(());
    }
    // A detached worktree no longer matches includeIf.onbranch. Read the
    // invoking checkout last and keep its rules for every nested clone.
    let policy = transport_policy(release, working_copy)?;
    check_out_level(
        release,
        Counterpart::Related(working_copy),
        None,
        &policy,
        mode,
    )
}

#[derive(Default)]
struct TransportPolicy {
    protocols: BTreeMap<String, String>,
    // One mirror can have multiple insteadOf prefixes. Git selects the longest.
    rewrites: Vec<(String, String)>,
}

fn transport_policy(
    release: &Utf8Path,
    working_copy: &Utf8Path,
) -> anyhow::Result<TransportPolicy> {
    let mut policy = TransportPolicy::default();
    for (repo, pattern) in [
        (release, r"^protocol(\..+)?\.allow$"),
        (
            working_copy,
            r"^(protocol(\..+)?\.allow|url\..+\.insteadof)$",
        ),
    ] {
        let mut command = git(repo);
        command.args(["config", "-z", "--get-regexp", pattern]);
        let Some(entries) = run_optional(command, "reading Git transport policy")? else {
            continue;
        };
        for entry in entries.split_terminator('\0') {
            let (key, value) = entry
                .split_once('\n')
                .context("missing Git transport policy value")?;
            if key.starts_with("url.") {
                policy.rewrites.push((key.to_owned(), value.to_owned()));
            } else {
                policy.protocols.insert(key.to_owned(), value.to_owned());
            }
        }
    }
    Ok(policy)
}

#[derive(Clone, Copy)]
enum Counterpart<'a> {
    Related(&'a Utf8Path),
    OptOutsOnly(&'a Utf8Path),
    Absent,
}

/// The working copy determines which submodules are initialized. The release
/// determines where its relative URLs point.
fn check_out_level(
    release: &Utf8Path,
    working_copy: Counterpart<'_>,
    released_url: Option<&str>,
    policy: &TransportPolicy,
    mode: SubmoduleCheckout,
) -> anyhow::Result<()> {
    let declared = declared(release)?;
    if declared.is_empty() {
        return Ok(());
    }
    let current = match working_copy {
        Counterpart::Related(dir) => declared_with_config(dir)?,
        Counterpart::OptOutsOnly(dir) => self::declared(dir)?
            .into_iter()
            .map(|(name, module)| (name, (module, None)))
            .collect(),
        Counterpart::Absent => BTreeMap::new(),
    };
    let remote;
    let base = match (released_url, working_copy) {
        (None, Counterpart::Related(dir)) => {
            remote = anchored(dir, remote_url(dir)?);
            Some(remote.as_str())
        }
        _ => released_url,
    };

    let (required, optional) = select_submodules(&declared, &current, working_copy, base, mode);
    for submodule in &required {
        check_out_tree(release, submodule, policy, mode)?;
    }
    // Optional all the way down: whatever fails below one only warns.
    for submodule in &optional {
        if let Err(error) = check_out_tree(release, submodule, policy, mode) {
            warn!("{error:?}");
        }
    }
    Ok(())
}

fn check_out_tree(
    release: &Utf8Path,
    submodule: &Selected<'_>,
    policy: &TransportPolicy,
    mode: SubmoduleCheckout,
) -> anyhow::Result<()> {
    check_out_submodule(release, submodule, policy)?;
    let restored = release.join(submodule.path);
    if !restored.join(".gitmodules").try_exists()? {
        return Ok(());
    }
    let counterpart = match submodule.sources.first() {
        Some(Source::WorkingCopy {
            path,
            verify_history,
        }) => {
            if !verify_history || shares_history(path, submodule.commit, &restored) {
                Counterpart::Related(path)
            } else if mode == SubmoduleCheckout::Initialized
                && (is_shallow(path)? || is_shallow(&restored)?)
            {
                // A stale mirror and a depth-limited checkout can each lack the
                // other's tip. Neither proves replacement or a common source.
                Counterpart::OptOutsOnly(path)
            } else {
                Counterpart::Absent
            }
        }
        _ => Counterpart::Absent,
    };
    check_out_level(
        &restored,
        counterpart,
        submodule.released_url.as_deref(),
        policy,
        mode,
    )
}

fn is_shallow(repo: &Utf8Path) -> anyhow::Result<bool> {
    let mut command = git(repo);
    command.args(["rev-parse", "--is-shallow-repository"]);
    Ok(run(command, "checking shallow history")?
        .trim_end()
        .parse()?)
}

// A replacement can retain old objects after fetch. Only a related HEAD
// makes the current nested checkout relevant to the released history.
fn shares_history(checkout: &Utf8Path, commit: &str, restored: &Utf8Path) -> bool {
    if has_merge_base(checkout, commit) {
        return true;
    }
    // A shallow checkout can lack the release commit. The full mirror
    // we just restored can still connect the two tips.
    let mut head = git(checkout);
    head.args(["rev-parse", "--verify", "HEAD"]);
    run(head, "git rev-parse HEAD").is_ok_and(|tip| has_merge_base(restored, tip.trim_end()))
}

fn has_merge_base(checkout: &Utf8Path, commit: &str) -> bool {
    git(checkout)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["merge-base", commit, "HEAD"])
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Reserve stronger matches on both sides before considering a weaker key.
/// A shared URL alone cannot tell which checkout the operator opted out of.
fn matching_sections<'a>(
    declared: &'a BTreeMap<String, Declared>,
    current: &'a BTreeMap<String, (Declared, Option<String>)>,
) -> BTreeMap<&'a str, &'a str> {
    let mut matched = BTreeMap::new();
    let mut remaining = BTreeMap::new();
    let mut candidates: BTreeMap<_, _> = current
        .iter()
        .map(|(name, (module, _))| (name.as_str(), module))
        .collect();
    for (name, module) in declared {
        if candidates.remove(name.as_str()).is_some() {
            matched.insert(name.as_str(), name.as_str());
        } else {
            remaining.insert(name.as_str(), module);
        }
    }

    reserve_matches(&mut remaining, &mut candidates, &mut matched, |m| {
        Some((m.url.as_deref()?, m.path.as_str()))
    });
    reserve_matches(&mut remaining, &mut candidates, &mut matched, |m| {
        m.url.as_deref()
    });
    reserve_matches(&mut remaining, &mut candidates, &mut matched, |m| {
        Some(m.path.as_str())
    });
    matched
}

fn reserve_matches<'a, K: Ord>(
    remaining: &mut BTreeMap<&'a str, &'a Declared>,
    candidates: &mut BTreeMap<&'a str, &'a Declared>,
    matched: &mut BTreeMap<&'a str, &'a str>,
    key: impl Fn(&'a Declared) -> Option<K> + Copy,
) {
    if remaining.is_empty() || candidates.is_empty() {
        return;
    }
    let available = unique_sections(candidates, key);
    for (key, old) in unique_sections(remaining, key) {
        if let (Some(old), Some(&Some(new))) = (old, available.get(&key)) {
            matched.insert(old, new);
            candidates.remove(new);
            remaining.remove(old);
        }
    }
}

/// Keep duplicate keys ambiguous even when a third section uses the same key.
fn unique_sections<'a, K: Ord>(
    modules: &BTreeMap<&'a str, &'a Declared>,
    key: impl Fn(&'a Declared) -> Option<K>,
) -> BTreeMap<K, Option<&'a str>> {
    let mut names = BTreeMap::new();
    for (&name, &module) in modules {
        if let Some(key) = key(module) {
            names
                .entry(key)
                .and_modify(|value| *value = None)
                .or_insert(Some(name));
        }
    }
    names
}

/// Select required and optional checkouts before fetching any of them.
fn select_submodules<'a>(
    declared: &'a BTreeMap<String, Declared>,
    current: &BTreeMap<String, (Declared, Option<String>)>,
    working_copy: Counterpart<'_>,
    base: Option<&str>,
    mode: SubmoduleCheckout,
) -> (Vec<Selected<'a>>, Vec<Selected<'a>>) {
    let mut required = Vec::new();
    let mut optional = Vec::new();
    let section_names = matching_sections(declared, current);
    for (name, submodule) in declared {
        // Git ignores such a name (and checks out nothing); it would also
        // place the module's repository outside `modules/`.
        if !is_valid_name(name) {
            warn!(
                "submodule name {name:?} of the release is refused by git; it is not checked out"
            );
            continue;
        }
        let Some(released_url) = &submodule.url else {
            warn!("submodule {name} of the release has no URL; it is not checked out");
            continue;
        };
        let released = || match base {
            Some(base) => resolve_url(base, released_url),
            // A mirror's local path is not a base for historical relative URLs.
            None if released_url.starts_with("./") || released_url.starts_with("../") => {
                anyhow::bail!("missing parent URL for relative submodule URL")
            }
            None => Ok(released_url.clone()),
        };
        let selected = |sources, released_url| Selected {
            name,
            path: &submodule.path,
            commit: &submodule.commit,
            sources,
            released_url,
        };
        let mut try_release_url = || match released() {
            Ok(url) => optional.push(selected(vec![Source::Url(url.clone())], Some(url))),
            Err(error) => warn!("cannot resolve release URL of submodule {name}: {error:#}"),
        };
        let matched = section_names
            .get(name.as_str())
            .and_then(|&name| current.get(name));
        if let (Counterpart::OptOutsOnly(dir), Some((module, _))) = (working_copy, matched)
            && !dir.join(&module.path).join(".git").exists()
        {
            continue;
        }
        let (Counterpart::Related(dir), Some((current, configured))) = (working_copy, matched)
        else {
            try_release_url();
            continue;
        };
        let checkout = dir.join(&current.path);
        if !checkout.join(".git").exists() {
            // Only an explicit opt-in permits an extra download here.
            if mode == SubmoduleCheckout::All {
                try_release_url();
            } else if current.path != submodule.path {
                warn!(
                    "skipping release submodule {name} at {}: working copy at {} is uninitialized",
                    submodule.path, current.path
                );
            }
            continue;
        }
        // A shallow checkout can lack the release commit even when the
        // configured mirror has it. A changed URL affects whether failure
        // is fatal, not the order in which we try the sources.
        let unchanged = current.url.as_ref() == Some(released_url);
        let released = released();
        let mirror = configured
            .as_ref()
            .filter(|url| Some(*url) != released.as_ref().ok());
        let mut sources = vec![Source::WorkingCopy {
            path: checkout,
            verify_history: !unchanged || mirror.is_some(),
        }];
        if let Some(url) = mirror {
            sources.push(Source::Url(url.clone()));
        }
        let parent_url = match released {
            Ok(url) => {
                sources.push(Source::Url(url.clone()));
                Some(url)
            }
            Err(error) => {
                sources.push(Source::Unresolved(error));
                None
            }
        };
        let selection = selected(sources, parent_url);
        if unchanged {
            required.push(selection);
        } else {
            optional.push(selection);
        }
    }

    (required, optional)
}

/// Check out one submodule of `repo` at the commit `repo` records, from the
/// first of its sources that has it.
fn check_out_submodule(
    repo: &Utf8Path,
    submodule: &Selected<'_>,
    policy: &TransportPolicy,
) -> anyhow::Result<()> {
    // A dot names the shared modules directory, so even cleanup would affect siblings.
    anyhow::ensure!(
        submodule
            .name
            .split(['/', '\\'])
            .any(|part| !matches!(part, "" | ".")),
        "cannot check out submodule {} without a distinct module directory",
        submodule.path
    );
    // Section names share a directory tree. A previously restored "a/b"
    // owns data under "a" even when their checkout paths are unrelated.
    let module = module_directory(repo, submodule.name)?;
    anyhow::ensure!(
        !module.try_exists()?,
        "submodule {} would reuse existing Git metadata",
        submodule.path
    );
    let mut failures = Vec::new();
    for source in &submodule.sources {
        let url = match source {
            Source::WorkingCopy { path, .. } => path.as_str(),
            Source::Url(url) => url.as_str(),
            Source::Unresolved(error) => {
                failures.push(format!("from its URL: {error:#}"));
                continue;
            }
        };
        match update(
            repo,
            submodule,
            url,
            policy,
            matches!(source, Source::WorkingCopy { .. }),
        ) {
            Ok(()) => return Ok(()),
            Err(error) => {
                debug!("{error:?}");
                failures.push(format!("from {}: {error:#}", source.describe()));
                discard_clone(&module, &repo.join(submodule.path))?;
            }
        }
    }
    anyhow::bail!(
        "cannot check out submodule {} of the release at {repo}:\n{}",
        submodule.path,
        failures.join("\n")
    )
}

/// Check out `submodule` in `repo` from `source`, whatever update procedure is
/// configured for it.
fn update(
    repo: &Utf8Path,
    submodule: &Selected<'_>,
    url: &str,
    policy: &TransportPolicy,
    local_checkout: bool,
) -> anyhow::Result<()> {
    debug!("checking out submodule {} in {repo}", submodule.path);
    let mut command = git(repo);
    // Without `--init`, git reads the URL and the active state from this
    // configuration instead of writing them into the repository's. Keys and
    // values go separately through the environment: a name can contain `=`,
    // and the URL can carry credentials.
    let url_key = format!("submodule.{}.url", submodule.name);
    let active_key = format!("submodule.{}.active", submodule.name);
    let mut config = vec![(active_key.as_str(), "true"), (url_key.as_str(), url)];
    config.extend(
        policy
            .protocols
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    );
    // Forward only matching rules. Unrelated mirror URLs can contain credentials.
    for (key, prefix) in &policy.rewrites {
        if url.starts_with(prefix) {
            config.push((key, prefix));
        }
    }
    if local_checkout
        && !policy.protocols.contains_key("protocol.file.allow")
        && !policy.protocols.contains_key("protocol.allow")
    {
        config.push(("protocol.file.allow", "always"));
    }
    add_config(&mut command, &config)?;
    // Paths are literal, not patterns.
    command.args([
        "--literal-pathspecs",
        "submodule",
        "update",
        "--checkout",
        "--",
    ]);
    command.arg(submodule.path);
    // A URL can carry a token in its path or query, which only it reveals,
    // and git reports it as an `insteadOf` rule rewrote it.
    let withheld = || {
        std::iter::once(url.to_owned())
            .chain(rewritten(repo, url, &config).filter(|rewritten| rewritten != url))
            .collect()
    };
    run_with(
        command,
        &format!("git submodule update of {}", submodule.path),
        withheld,
    )?;
    // Git can exit successfully after skipping an uninitialized path.
    // Without its own .git, rev-parse would read the parent repository.
    let checkout = repo.join(submodule.path);
    anyhow::ensure!(
        checkout.join(".git").try_exists()?,
        "Git skipped {}",
        submodule.path
    );
    let mut head = git(&checkout);
    head.args(["rev-parse", "--verify", "HEAD"]);
    let actual = run(head, "git rev-parse HEAD")?;
    anyhow::ensure!(
        actual.trim_end() == submodule.commit,
        "expected {} at {}, found {}",
        submodule.commit,
        submodule.path,
        actual.trim_end()
    );
    Ok(())
}

/// Run git with `args` in `repo` to fetch from a remote of the checked-out
/// `submodule`. As in [`update`], an error withholds the URLs of the remotes.
pub(crate) fn fetch_from_remote(
    repo: &Utf8Path,
    submodule: &Utf8Path,
    args: &[&str],
) -> anyhow::Result<()> {
    let mut command = git(repo);
    command.args(args);
    let withheld = || {
        let mut remotes = git(submodule);
        remotes.args(["config", "-z", "--get-regexp", r"^remote\..*\.url$"]);
        let urls = run_optional(remotes, "reading the remotes").unwrap_or_else(|error| {
            debug!("{error:#}");
            None
        });
        urls.unwrap_or_default()
            .split_terminator('\0')
            .filter_map(|entry| Some(entry.split_once('\n')?.1.to_owned()))
            .flat_map(|url| {
                let rewritten = rewritten(submodule, &url, &[]);
                std::iter::once(url).chain(rewritten)
            })
            .collect()
    };
    run_with(command, "git fetch of a submodule", withheld)?;
    Ok(())
}

/// `url` as git's `url.<base>.insteadOf` rules rewrite it, when git can tell.
fn rewritten(repo: &Utf8Path, url: &str, config: &[(&str, &str)]) -> Option<String> {
    let mut command = git(repo);
    // Resolve with exactly the same rules as the failed checkout.
    if let Err(error) = add_config(&mut command, config) {
        debug!("{error:#}");
        return None;
    }
    command.args(["ls-remote", "--get-url", "--", url]);
    match run(command, "git ls-remote --get-url") {
        Ok(rewritten) => Some(rewritten.trim_end_matches('\n').to_owned()),
        // The URL as given is withheld regardless.
        Err(error) => {
            debug!("{error:#}");
            None
        }
    }
}

fn module_directory(repo: &Utf8Path, name: &str) -> anyhow::Result<Utf8PathBuf> {
    let mut command = git(repo);
    command.args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        &format!("modules/{name}"),
    ]);
    let module = run(command, "git rev-parse --git-path")?;
    Ok(Utf8PathBuf::from(module.trim_end_matches('\n')))
}

/// Remove only the failed clone before trying another source.
fn discard_clone(module: &Utf8Path, checkout: &Utf8Path) -> anyhow::Result<()> {
    if module.try_exists()? {
        fs_err::remove_dir_all(module)?;
    }
    if checkout.try_exists()? {
        fs_err::remove_dir_all(checkout)?;
    }
    fs_err::create_dir_all(checkout)?;
    Ok(())
}

/// Add `entries` to the configuration git reads from the environment, after
/// any the caller's environment already sets.
fn add_config(command: &mut Command, entries: &[(&str, &str)]) -> anyhow::Result<()> {
    let inherited = match std::env::var("GIT_CONFIG_COUNT") {
        Ok(count) => count
            .parse::<usize>()
            .with_context(|| format!("invalid GIT_CONFIG_COUNT {count:?}"))?,
        Err(_) => 0,
    };
    for (index, &(key, value)) in (inherited..).zip(entries) {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    command.env("GIT_CONFIG_COUNT", (inherited + entries.len()).to_string());
    Ok(())
}

/// Only indexed gitlinks need declarations. A stale `.gitmodules` can be
/// malformed even when the repository has no submodules left.
fn declared(repo: &Utf8Path) -> anyhow::Result<BTreeMap<String, Declared>> {
    let gitmodules = repo.join(".gitmodules");
    if !gitmodules.try_exists()? {
        return Ok(BTreeMap::new());
    }
    let gitlinks = gitlinks(repo)?;
    if gitlinks.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut command = git(repo);
    command
        .args(["config", "-z", "-f", ".gitmodules"])
        .args(["--get-regexp", r"^submodule\..*\.(path|url)$"]);
    let Some(entries) = run_optional(command, &format!("reading {gitmodules}"))? else {
        return Ok(BTreeMap::new());
    };
    let mut declared = BTreeMap::new();
    let mut urls = BTreeMap::new();
    for entry in entries.split_terminator('\0') {
        let (key, value) = entry
            .split_once('\n')
            .with_context(|| format!("invalid entry {entry:?} in {gitmodules}"))?;
        let key = key
            .strip_prefix("submodule.")
            .with_context(|| format!("invalid key {key:?} in {gitmodules}"))?;
        if let Some(name) = key.strip_suffix(".path") {
            let Some(commit) = gitlinks.get(value) else {
                declared.remove(name);
                continue;
            };
            declared.insert(
                name.to_owned(),
                Declared {
                    path: value.to_owned(),
                    commit: commit.clone(),
                    url: None,
                },
            );
        } else if let Some(name) = key.strip_suffix(".url") {
            urls.insert(name.to_owned(), value.to_owned());
        }
    }
    for (name, url) in urls {
        if let Some(submodule) = declared.get_mut(&name) {
            submodule.url = Some(url);
        }
    }
    Ok(declared)
}

/// The submodules the repository at `dir` declares and has a gitlink for,
/// each with the URL its configuration holds for it.
fn declared_with_config(
    dir: &Utf8Path,
) -> anyhow::Result<BTreeMap<String, (Declared, Option<String>)>> {
    declared(dir)?
        .into_iter()
        .map(|(name, submodule)| {
            let configured =
                config(dir, &format!("submodule.{name}.url"))?.map(|url| anchored(dir, url));
            Ok((name, (submodule, configured)))
        })
        .collect()
}

/// Indexed gitlink paths and the exact commits they require.
fn gitlinks(repo: &Utf8Path) -> anyhow::Result<BTreeMap<String, String>> {
    let mut command = git(repo);
    command.args(["ls-files", "--stage", "-z"]);
    let index = run_with(command, "git ls-files", Vec::new)?;
    let mut links = BTreeMap::new();
    // With -z ordinary filenames are arbitrary bytes. Decode only gitlinks.
    for entry in index.split(|&byte| byte == 0) {
        let Some(link) = entry.strip_prefix(b"160000 ") else {
            continue;
        };
        let (metadata, path) = std::str::from_utf8(link)
            .context("non-UTF-8 gitlink")?
            .split_once('\t')
            .context("missing gitlink path")?;
        let (commit, _) = metadata.split_once(' ').context("missing gitlink stage")?;
        links.insert(path.to_owned(), commit.to_owned());
    }
    Ok(links)
}

/// The URL of the remote git resolves relative submodule URLs against: the
/// current branch's remote, `origin` otherwise, or the repository itself
/// when that remote has no URL.
fn remote_url(repo: &Utf8Path) -> anyhow::Result<String> {
    let mut command = git(repo);
    command.args(["symbolic-ref", "-q", "--short", "HEAD"]);
    let branch_remote = match run_optional(command, "git symbolic-ref")? {
        Some(branch) => config(repo, &format!("branch.{}.remote", branch.trim_end()))?,
        None => None,
    };
    let remote = branch_remote.unwrap_or_else(|| "origin".to_owned());
    Ok(config(repo, &format!("remote.{remote}.url"))?.unwrap_or_else(|| repo.to_string()))
}

/// Resolve a submodule URL against the superproject's remote URL, as git's
/// `relative_url` does: a URL starting with `./` or `../` is relative to
/// `remote`, any other is used as is.
fn resolve_url(remote: &str, url: &str) -> anyhow::Result<String> {
    if !url.starts_with("./") && !url.starts_with("../") {
        return Ok(url.to_owned());
    }
    // Git drops a single trailing separator; any other is a path component.
    let mut base = remote.strip_suffix('/').unwrap_or(remote).to_owned();
    let is_relative = is_local_not_ssh(&base) && !Utf8Path::new(&base).is_absolute();
    if is_relative && !base.starts_with("./") && !base.starts_with("../") {
        base.insert_str(0, "./");
    }
    let mut rest = url;
    let mut colon_separated = false;
    loop {
        if let Some(stripped) = rest.strip_prefix("../") {
            rest = stripped;
            if let Some(slash) = base.rfind('/') {
                base.truncate(slash);
            } else if let Some(colon) = base.rfind(':') {
                base.truncate(colon);
                colon_separated = true;
            } else if is_relative || base == "." {
                anyhow::bail!("cannot strip one component off url {base:?}");
            } else {
                ".".clone_into(&mut base);
            }
        } else if let Some(stripped) = rest.strip_prefix("./") {
            rest = stripped;
        } else {
            break;
        }
    }
    let separator = if colon_separated { ":" } else { "/" };
    let resolved = format!(
        "{base}{separator}{}",
        rest.strip_suffix('/').unwrap_or(rest)
    );
    Ok(resolved
        .strip_prefix("./")
        .map_or_else(|| resolved.clone(), str::to_owned))
}

/// `url`, read from the configuration of the repository at `dir`, usable from
/// any directory: git reads a relative local path from the repository's
/// directory, and the release is checked out elsewhere.
fn anchored(dir: &Utf8Path, url: String) -> String {
    if is_local_not_ssh(&url) && Utf8Path::new(&url).is_relative() {
        dir.join(url).into_string()
    } else {
        url
    }
}

/// Whether `url` is a local path rather than a URL or an scp-like address.
fn is_local_not_ssh(url: &str) -> bool {
    match url.find(':') {
        None => true,
        Some(colon) => url.find('/').is_some_and(|slash| slash < colon),
    }
}

/// The value of `key` in the configuration of `repo`, if set.
fn config(repo: &Utf8Path, key: &str) -> anyhow::Result<Option<String>> {
    let mut command = git(repo);
    command.args(["config", "--get", key]);
    let value = run_optional(command, &format!("reading {key}"))?;
    Ok(value.map(|value| value.trim_end_matches('\n').to_owned()))
}

fn git(repo: &Utf8Path) -> Command {
    let mut command = Command::new("git");
    // A hook's repository paths override -C, even for a different worktree.
    // Keep command-scope configuration, including transport restrictions.
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(key);
    }
    // GIT_CONFIG redirects only `git config`. Read the same transport rules
    // and remotes that Git uses for the actual checkout.
    command.env_remove("GIT_CONFIG");
    command.arg("-C").arg(repo);
    command
}

/// Whether git accepts `name` as a submodule name: not empty, and without a
/// `..` component on either separator, so that its repository stays under
/// `modules/` (git's `check_submodule_name`).
fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && !name.split(['/', '\\']).any(|component| component == "..")
}

/// The authority of the `scheme://` URL `after` starts right after: it ends
/// at the path, query or fragment (RFC 3986 3.2), and no URL holds
/// whitespace. Userinfo can hold quotes (RFC 3986 3.2.1).
fn authority_len(after: &str) -> usize {
    after
        .find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
        .unwrap_or(after.len())
}

/// `url` without its userinfo, as git shows some URLs.
fn without_userinfo(url: &str) -> Option<String> {
    let scheme_end = url.find("://")? + 3;
    let authority = &url[scheme_end..scheme_end + authority_len(&url[scheme_end..])];
    let at = authority.rfind('@')?;
    Some(format!(
        "{}{}",
        &url[..scheme_end],
        &url[scheme_end + at + 1..]
    ))
}

/// `text` with credentials removed from the URLs it names, as git repeats
/// URLs in its errors: each of `urls` (the URLs given to git, which can
/// carry a token in their path) wholly, with or without its userinfo, and
/// the userinfo and query of other URLs outside submodule downloads.
fn redact(text: &str, urls: &[&str]) -> String {
    let mut text = text.to_owned();
    // An insteadOf rewrite can extend the original URL with a private path.
    // Match longer forms first, including those Git prints without userinfo.
    let stripped: Vec<_> = urls
        .iter()
        .filter_map(|url| without_userinfo(url))
        .collect();
    let mut forms: Vec<_> = urls
        .iter()
        .copied()
        .chain(stripped.iter().map(String::as_str))
        // A file transport failure can print just the local path.
        .chain(urls.iter().filter_map(|url| url.strip_prefix("file://")))
        .filter(|form| !form.is_empty())
        .collect();
    forms.sort_unstable_by_key(|form| std::cmp::Reverse(form.len()));
    if !forms.is_empty() {
        // Git may follow a redirect to a token-bearing path. Mask the entire
        // target before replacing a configured URL that could be its prefix.
        text = withhold_transfer_urls(&text, &forms);
    }
    for form in forms {
        text = text.replace(form, "<submodule URL>");
    }
    let mut redacted = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(scheme_end) = rest.find("://") {
        let (before, after) = rest.split_at(scheme_end + 3);
        redacted.push_str(before);
        let (authority, tail) = after.split_at(authority_len(after));
        match authority.rfind('@') {
            Some(at) => {
                redacted.push_str("***");
                redacted.push_str(&authority[at..]);
            }
            None => redacted.push_str(authority),
        }
        // A query can carry a token, as a signed URL does.
        let path_len = tail
            .find(|c: char| matches!(c, '?' | '\'' | '"') || c.is_whitespace())
            .unwrap_or(tail.len());
        let (path, tail) = tail.split_at(path_len);
        redacted.push_str(path);
        rest = match tail.strip_prefix('?') {
            Some(query) => {
                redacted.push_str("?***");
                &query[query.find(char::is_whitespace).unwrap_or(query.len())..]
            }
            None => tail,
        };
    }
    redacted.push_str(rest);
    redacted
}

fn withhold_transfer_urls(text: &str, forms: &[&str]) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(colon) = rest.find("://") {
        let start = rest[..colon]
            .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            .len();
        let url = &rest[start..];
        let token = url.split_whitespace().next().unwrap_or_default();
        // A known local file URL can contain unescaped spaces.
        let known = forms
            .iter()
            .find(|form| url.starts_with(**form))
            .map_or(0, |form| form.len());
        let end = token.trim_end_matches(['\'', '"', ':']).len().max(known);
        result.push_str(&rest[..start]);
        result.push_str("<submodule URL>");
        rest = &url[end..];
    }
    result.push_str(rest);
    result
}

/// The stderr of `output`, safe to show (see [`redact`]).
fn stderr(output: &std::process::Output, urls: &[&str]) -> String {
    redact(String::from_utf8_lossy(&output.stderr).trim_end(), urls)
}

/// Run `command`, failing on any non-zero exit. Errors name the command by
/// `description` only, its arguments and environment can hold credentials,
/// and carry git's message with the credentials of the URLs it names
/// removed.
fn run(command: Command, description: &str) -> anyhow::Result<String> {
    String::from_utf8(run_with(command, description, Vec::new)?)
        .with_context(|| format!("non-UTF-8 output of {description}"))
}

/// [`run`] a command given URLs, which its errors withhold wholly: `urls`
/// lists them, called only once the command failed.
fn run_with(
    mut command: Command,
    description: &str,
    urls: impl FnOnce() -> Vec<String>,
) -> anyhow::Result<Vec<u8>> {
    let output = command
        .output()
        .with_context(|| format!("cannot run {description}"))?;
    if !output.status.success() {
        let urls = urls();
        let urls: Vec<&str> = urls.iter().map(String::as_str).collect();
        anyhow::bail!("{description} failed: {}", stderr(&output, &urls));
    }
    Ok(output.stdout)
}

/// Run `command`, whose exit code 1 means nothing was found.
fn run_optional(mut command: Command, description: &str) -> anyhow::Result<Option<String>> {
    let output = command
        .output()
        .with_context(|| format!("cannot run {description}"))?;
    match output.status.code() {
        Some(0) => String::from_utf8(output.stdout)
            .map(Some)
            .with_context(|| format!("non-UTF-8 output of {description}")),
        Some(1) => Ok(None),
        _ => anyhow::bail!("{description} failed: {}", stderr(&output, &[])),
    }
}

#[cfg(test)]
mod regression_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_urls_resolve_as_git_resolves_them() {
        for (remote, url, expected) in [
            (
                "https://example.com/group/app.git",
                "../dep.git",
                "https://example.com/group/dep.git",
            ),
            (
                "https://example.com/group/app.git/",
                "../dep.git",
                "https://example.com/group/dep.git",
            ),
            (
                "https://example.com/group/app",
                "../../other/dep",
                "https://example.com/other/dep",
            ),
            (
                "https://example.com/group/app",
                "./dep",
                "https://example.com/group/app/dep",
            ),
            (
                "git@example.com:group/app.git",
                "../dep.git",
                "git@example.com:group/dep.git",
            ),
            (
                "git@example.com:app.git",
                "../dep.git",
                "git@example.com:dep.git",
            ),
            ("/srv/git/app", "../dep", "/srv/git/dep"),
            ("repos/app", "../dep", "repos/dep"),
            (
                "https://example.com/group/app",
                "https://other.com/dep",
                "https://other.com/dep",
            ),
            ("https://example.com/group/app", "/srv/dep", "/srv/dep"),
        ] {
            assert_eq!(
                resolve_url(remote, url).unwrap(),
                expected,
                "{remote} + {url}"
            );
        }
    }

    /// Git drops one trailing separator of the remote and of the URL, so the
    /// others count as directory components.
    #[test]
    fn only_one_trailing_separator_is_dropped() {
        for (remote, url, expected) in [
            (
                "https://example.com/group/app//",
                "../dep",
                "https://example.com/group/app/dep",
            ),
            (
                "https://example.com/group/app",
                "../dep//",
                "https://example.com/group/dep/",
            ),
        ] {
            assert_eq!(
                resolve_url(remote, url).unwrap(),
                expected,
                "{remote} + {url}"
            );
        }
    }

    /// Git repeats a URL in its errors with any credentials it carries: they
    /// do not reach the error a failed command returns.
    #[test]
    fn credentials_in_git_errors_are_redacted() {
        let dir = crate::fs_utils::Utf8TempDir::new().unwrap();
        let mut command = git(dir.path());
        command.args(["init", "-q"]);
        run(command, "git init").unwrap();
        // Git repeats the unmatched pathspec verbatim.
        let mut command = git(dir.path());
        command.args(["checkout", "https://user:s3cret@example.com/dep.git"]);
        let error = format!("{:#}", run(command, "git checkout").unwrap_err());
        assert!(!error.contains("s3cret"), "{error}");
        assert!(error.contains("example.com/dep.git"), "{error}");
    }

    #[test]
    fn userinfo_is_redacted_from_every_url() {
        assert_eq!(
            redact(
                "clone of 'https://user:pw@host/a' and ssh://git@host:22/b, not a@b or file:///c",
                &[]
            ),
            "clone of 'https://***@host/a' and ssh://***@host:22/b, not a@b or file:///c"
        );
    }

    /// Userinfo can hold a quote (RFC 3986 3.2.1): the authority runs to the
    /// path, query or fragment, not to the quote.
    #[test]
    fn userinfo_with_a_quote_is_redacted() {
        assert_eq!(
            redact("'https://user:pa'ss@host/x'", &[]),
            "'https://***@host/x'"
        );
    }

    /// A query can carry a token, as a signed URL does.
    #[test]
    fn queries_are_redacted_from_every_url() {
        assert_eq!(
            redact("access to 'https://host/a?token=s3cret' denied", &[]),
            "access to 'https://host/a?*** denied"
        );
    }

    /// A URL given to git can carry a token in its path: it is withheld
    /// wherever git repeats it, with or without the userinfo git may strip.
    #[test]
    fn urls_given_to_git_are_withheld() {
        let url = "https://user:pw@host/T0KEN/dep.git";
        for text in [
            "fatal: repository 'https://user:pw@host/T0KEN/dep.git/' not found",
            "fatal: unable to access 'https://host/T0KEN/dep.git/': 403",
        ] {
            let redacted = redact(text, &[url]);
            assert!(!redacted.contains("T0KEN"), "{redacted}");
            assert!(!redacted.contains("pw"), "{redacted}");
        }
    }

    /// Git repeats an scp-like URL verbatim, so one given to it is withheld
    /// as well, its user and path being able to carry a token.
    #[test]
    fn scp_like_urls_given_to_git_are_withheld() {
        let url = "t0ken@host:SECRET/dep.git";
        let redacted = redact(
            "fatal: 't0ken@host:SECRET/dep.git' does not appear to be a git repository",
            &[url],
        );
        assert_eq!(
            redacted,
            "fatal: '<submodule URL>' does not appear to be a git repository"
        );
    }

    /// An empty URL given to git withholds nothing, rather than matching
    /// everywhere.
    #[test]
    fn an_empty_url_given_to_git_withholds_nothing() {
        assert_eq!(redact("fatal: no", &[""]), "fatal: no");
    }

    /// A name with a `..` component, which git refuses, names a directory
    /// outside the repository's metadata: the checkout skips it and removes
    /// nothing there.
    #[test]
    fn a_name_climbing_out_of_the_metadata_removes_nothing() {
        let dir = crate::fs_utils::Utf8TempDir::new().unwrap();
        let git_ok = |repo: &Utf8Path, args: &[&str]| {
            // The identity is set here: a runner has no global one.
            let mut command = git(repo);
            command
                .args(["-c", "protocol.file.allow=always"])
                .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
                .args(args);
            run(command, "git").unwrap();
        };
        let victim = dir.path().join("victim");
        fs_err::create_dir_all(&victim).unwrap();
        fs_err::write(victim.join("keep"), "").unwrap();
        let dep = dir.path().join("dep");
        fs_err::create_dir_all(&dep).unwrap();
        git_ok(&dep, &["init", "-q"]);
        git_ok(&dep, &["commit", "-q", "--allow-empty", "-m", "dep"]);
        let superproject = dir.path().join("super");
        fs_err::create_dir_all(&superproject).unwrap();
        git_ok(&superproject, &["init", "-q"]);
        git_ok(
            &superproject,
            &["submodule", "add", "-q", dep.as_str(), "dep"],
        );
        git_ok(
            &superproject,
            &[
                "config",
                "-f",
                ".gitmodules",
                "--rename-section",
                "submodule.dep",
                "submodule.../../../victim",
            ],
        );
        git_ok(&superproject, &["commit", "-qam", "release"]);
        let release = dir.path().join("release");
        git_ok(
            &superproject,
            &["worktree", "add", "-q", "--detach", release.as_str()],
        );

        check_out(&release, &superproject, SubmoduleCheckout::Initialized).unwrap();
        assert!(victim.join("keep").exists(), "removed outside the metadata");
    }

    #[test]
    fn git_refuses_names_with_a_parent_component() {
        for name in ["../x", "a/../x", "a\\..\\x", "..", ""] {
            assert!(!is_valid_name(name), "{name:?}");
        }
        for name in ["a..b", "..a", "a/..b", "vendor/dep", "a=b"] {
            assert!(is_valid_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_relative_url_cannot_climb_above_a_relative_remote() {
        assert!(resolve_url("app", "../../dep").is_err());
    }
}
