//! GitHub API client wrapper.

use octocrab::Octocrab;
use reqwest::header::HeaderValue;

use crate::error::{Error, Result};
use crate::git::{GitHubRepo, TokenSource, is_ref_name};

use super::models::{PullRequest, Release, ReleaseAsset, RepoMeta, cross_repository};

/// Why `token` cannot authenticate to GitHub, or `None` when it can be sent
/// (which says nothing about GitHub accepting it).
///
/// A token is sent as the header `Authorization: Bearer <token>`: octocrab
/// panics when that is not a valid header value, so the same parser (its
/// `http` crate, through reqwest) decides here. A blank token is refused too:
/// GitHub answers 401 to it, even for public data.
///
/// # Arguments
///
/// * `token` - The token exactly as it would be sent (nothing is trimmed)
///
/// # Returns
///
/// The reason, worded to follow the token (`it is blank`). It never tells
/// the token's text, its length, or where the character is.
pub fn token_problem(token: &str) -> Option<&'static str> {
    if HeaderValue::from_str(&format!("Bearer {token}")).is_ok() {
        return token.trim().is_empty().then_some("it is blank");
    }
    // Only the wording: the parser above has already refused the token.
    Some(if !token.is_ascii() {
        "it contains a non-ASCII character"
    } else if token.contains(['\r', '\n']) {
        "it contains a line break (does it come from a file with Windows line endings?)"
    } else {
        "it contains a control character"
    })
}

/// The error for a token that cannot be sent; it never holds the token.
///
/// # Arguments
///
/// * `problem` - What is wrong with it ([`token_problem`])
/// * `source` - Where it was found, when known
fn unusable_token(problem: &str, source: Option<TokenSource>) -> Error {
    let origin = source.map_or_else(String::new, |source| format!(" (source: {source})"));
    Error::Config(format!(
        "the GitHub token{origin} cannot be used: {problem}"
    ))
}

/// GitHub API client.
pub struct GitHubClient {
    inner: Octocrab,
    /// Stored token for authenticated downloads.
    token: Option<String>,
}

impl GitHubClient {
    /// Create a new GitHub client with the given token. When the token's
    /// source is known, use [`GitHubClient::from_source`], whose error names
    /// it.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a token that cannot be sent ([`token_problem`]),
    /// without quoting it; [`Error::GitHub`] when the client cannot be built.
    pub fn new(token: &str) -> Result<Self> {
        Self::authenticated(token, None, None)
    }

    /// [`GitHubClient::new`], for a token found in `source`.
    ///
    /// # Errors
    ///
    /// As [`GitHubClient::new`]; the error of an unusable token names
    /// `source`.
    pub fn from_source(token: &str, source: TokenSource) -> Result<Self> {
        Self::authenticated(token, Some(source), None)
    }

    /// A client that sends `token`, checked before octocrab gets it: octocrab
    /// panics on a token that is not a valid header value.
    ///
    /// # Arguments
    ///
    /// * `token` - The token, used as is
    /// * `source` - Where it was found, when known (only for the error)
    /// * `base_uri` - As for [`GitHubClient::build`]
    ///
    /// # Errors
    ///
    /// As [`GitHubClient::from_source`].
    fn authenticated(
        token: &str,
        source: Option<TokenSource>,
        base_uri: Option<&str>,
    ) -> Result<Self> {
        if let Some(problem) = token_problem(token) {
            return Err(unusable_token(problem, source));
        }
        Self::build(Some(token), base_uri)
    }

    /// Create a new GitHub client without authentication (rate-limited).
    pub fn anonymous() -> Result<Self> {
        Self::build(None, None)
    }

    /// Build the client every constructor returns.
    ///
    /// # Arguments
    ///
    /// * `token` - The token to send, already checked ([`token_problem`]);
    ///   `None` sends none
    /// * `base_uri` - The API root; `None` is GitHub's (tests pass a local
    ///   fake)
    ///
    /// # Errors
    ///
    /// [`Error::GitHub`] when `base_uri` is no URI or the client cannot be
    /// built.
    fn build(token: Option<&str>, base_uri: Option<&str>) -> Result<Self> {
        let mut builder = Octocrab::builder();
        if let Some(base_uri) = base_uri {
            builder = builder.base_uri(base_uri)?;
        }
        if let Some(token) = token {
            builder = builder.personal_token(token.to_string());
        }
        Ok(Self {
            inner: builder.build()?,
            token: token.map(str::to_string),
        })
    }

    /// Returns a clone of the stored auth token, if any.
    ///
    /// Used to pass owned token data into spawned tasks that require `'static`.
    pub fn token(&self) -> Option<String> {
        self.token.clone()
    }

    /// An anonymous client whose API root is `base_uri` (a local fake
    /// GitHub in tests).
    #[cfg(test)]
    pub(crate) fn anonymous_at(base_uri: &str) -> Result<Self> {
        Self::build(None, Some(base_uri))
    }

    /// [`GitHubClient::new`] with the API root `base_uri` (a local fake
    /// GitHub in tests).
    #[cfg(test)]
    pub(crate) fn new_at(token: &str, base_uri: &str) -> Result<Self> {
        Self::authenticated(token, None, Some(base_uri))
    }

    /// Fetch a pull request by number.
    ///
    /// # Errors
    ///
    /// [`Error::GitHub`] for any failure, a missing PR (HTTP 404) included:
    /// the crate types the 404 as [`Error::RefNotFound`] where it resolves
    /// references.
    pub async fn get_pull_request(
        &self,
        owner: &str,
        repo: &str,
        pr_number: u64,
    ) -> Result<PullRequest> {
        let pr = self.inner.pulls(owner, repo).get(pr_number).await?;
        Ok(pull_request_from(pr, owner, repo, pr_number))
    }

    /// Fetch a repository's metadata: its canonical name, visibility and
    /// default branch. octocrab follows GitHub's redirect for a renamed or
    /// transferred repository, so `full_name` is the current name.
    ///
    /// # Arguments
    ///
    /// * `repo` - The repository, as typed (validated, so it is safe in
    ///   the URL)
    ///
    /// # Returns
    ///
    /// - `Ok(Some(meta))` - the repository exists and the client can see it
    /// - `Ok(None)` - HTTP 404: no such repository, or a private one the
    ///   client's token (if any) can't read
    /// - `Err(_)` - [`Error::GitHub`] with GitHub's message for any other
    ///   failure (401 bad token, 403 rate limit or SSO, outage, transport);
    ///   [`Error::Git`] when the answer lacks `full_name`, `private` or
    ///   `default_branch`, or holds an invalid one (fail closed)
    ///
    /// # Sources
    ///
    /// - GitHub REST API - Get a repository:
    ///   <https://docs.github.com/en/rest/repos/repos#get-a-repository>
    /// - octocrab `repos().get()`:
    ///   <https://docs.rs/octocrab/0.55/octocrab/repos/struct.RepoHandler.html#method.get>
    pub async fn get_repository(&self, repo: &GitHubRepo) -> Result<Option<RepoMeta>> {
        let result = self.inner.repos(repo.owner(), repo.repo()).get().await;
        match result {
            Ok(found) => repo_meta_from(found, repo).map(Some),
            Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Resolve a commit reference (full or abbreviated SHA) to its full SHA.
    ///
    /// Used by pre-clone ref resolution: `git ls-remote` can list branches
    /// and tags but cannot confirm an arbitrary commit exists, so commits
    /// are validated (and short SHAs expanded) through the GitHub commits
    /// API instead.
    ///
    /// The API also resolves branch and tag names (to their tip commit), so
    /// its answer only counts when the returned SHA starts with `reference`
    /// (case-insensitively): a branch named like a SHA (`deadbeef`) is "no
    /// such commit", never its tip.
    ///
    /// # Returns
    ///
    /// - `Ok(Some(full_sha))` — the commit exists
    /// - `Ok(None)` — no such commit (404), an unresolvable/ambiguous
    ///   reference (422), or a branch/tag name rather than a SHA
    /// - `Err(_)` — transport/auth/rate-limit failure (existence unknown)
    ///
    /// # Sources
    ///
    /// - GitHub REST API — Get a commit:
    ///   <https://docs.github.com/en/rest/commits/commits#get-a-commit>
    /// - octocrab `commits().get()`:
    ///   <https://docs.rs/octocrab/0.55/octocrab/commits/struct.CommitHandler.html#method.get>
    pub async fn get_commit_sha(
        &self,
        owner: &str,
        repo: &str,
        reference: &str,
    ) -> Result<Option<String>> {
        let result = self.inner.commits(owner, repo).get(reference).await;

        match result {
            Ok(commit) => Ok(names_commit(reference, &commit.sha).then_some(commit.sha)),
            Err(octocrab::Error::GitHub { source, .. })
                if matches!(source.status_code.as_u16(), 404 | 422) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Fetch the raw bytes of a single file at a git ref (commit SHA, branch,
    /// or tag) via the GitHub "Get repository content" API.
    ///
    /// Authenticated when a token is present, so it works for private repos and
    /// uses the higher authenticated rate limit. The `application/vnd.github.raw`
    /// media type returns the file bytes directly (no base64) and serves files up
    /// to 100 MB (the ~1 MB cap applies only to the base64 JSON form) — ample for
    /// the plugin header files this is used for.
    ///
    /// # Returns
    ///
    /// - `Ok(Some(bytes))` — the file exists at `git_ref`
    /// - `Ok(None)` — the file or ref does not exist (HTTP 404), so callers can
    ///   treat "not found" as "cannot fetch" without special-casing errors
    /// - `Err(_)` — transport/auth/rate-limit failure
    ///
    /// # Sources
    ///
    /// - GitHub REST API — Get repository content:
    ///   <https://docs.github.com/en/rest/repos/contents#get-repository-content>
    pub async fn get_file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        git_ref: &str,
    ) -> Result<Option<Vec<u8>>> {
        // `path` and `git_ref` come from trusted builder constants and resolved
        // commit SHAs (no spaces or reserved characters), so they are safe to
        // interpolate directly into the URL.
        let url =
            format!("https://api.github.com/repos/{owner}/{repo}/contents/{path}?ref={git_ref}");

        // `Client::builder().build()` surfaces a TLS-init failure as an error
        // rather than panicking (as `Client::new()` would), keeping this library
        // path panic-free.
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| crate::error::Error::Build(format!("Failed to build HTTP client: {e}")))?;
        let mut request = client
            .get(&url)
            .header("Accept", "application/vnd.github.raw")
            .header("User-Agent", "apvm");

        if let Some(token) = self.token.as_deref() {
            request = request.header("Authorization", format!("Bearer {token}"));
        }

        let response = request.send().await.map_err(|e| {
            crate::error::Error::Build(format!("Failed to request '{path}' at {git_ref}: {e}"))
        })?;

        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(crate::error::Error::Build(format!(
                "Failed to fetch '{path}' at {git_ref}: HTTP {}",
                response.status()
            )));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|e| {
                crate::error::Error::Build(format!("Failed to read '{path}' at {git_ref}: {e}"))
            })?
            .to_vec();

        Ok(Some(bytes))
    }

    /// Fetch a release by tag name.
    ///
    /// Returns `None` if no release exists for the given tag.
    pub async fn get_release_by_tag(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
    ) -> Result<Option<Release>> {
        let result = self
            .inner
            .repos(owner, repo)
            .releases()
            .get_by_tag(tag)
            .await;

        match result {
            Ok(release) => Ok(Some(Self::convert_release(&release))),
            Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Fetch the latest **stable** release (non-draft, non-prerelease).
    ///
    /// Uses GitHub's "Get the latest release" API endpoint which returns the
    /// most recent release that is not a draft and not a prerelease.
    ///
    /// # Sources
    ///
    /// - GitHub REST API:
    ///   <https://docs.github.com/en/rest/releases/releases#get-the-latest-release>
    /// - octocrab `get_latest()`:
    ///   <https://docs.rs/octocrab/0.55/octocrab/repos/struct.ReleasesHandler.html#method.get_latest>
    pub async fn get_latest_stable_release(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<Option<Release>> {
        let result = self.inner.repos(owner, repo).releases().get_latest().await;

        match result {
            Ok(release) => Ok(Some(Self::convert_release(&release))),
            Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Fetch the previous **stable** release (the second most recent
    /// non-draft, non-prerelease release).
    ///
    /// Lists releases ordered by `created_at` descending (GitHub's default),
    /// filters out drafts and prereleases, and returns the **second** match.
    /// Returns `Ok(None)` if fewer than 2 stable releases exist.
    ///
    /// # Sources
    ///
    /// - GitHub REST API — List releases:
    ///   <https://docs.github.com/en/rest/releases/releases#list-releases>
    /// - octocrab `list().per_page().send()`:
    ///   <https://docs.rs/octocrab/0.55/octocrab/repos/releases/struct.ReleasesHandler.html#method.list>
    /// - octocrab `Page<T>` (field `items: Vec<T>`):
    ///   <https://docs.rs/octocrab/0.55/octocrab/struct.Page.html>
    pub async fn get_previous_stable_release(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<Option<Release>> {
        self.get_nth_release(owner, repo, 1, true).await
    }

    /// Fetch the latest release of **any** kind (including prereleases,
    /// but never drafts).
    ///
    /// Lists releases ordered by `created_at` descending, skips drafts, and
    /// returns the first non-draft release (which may be a prerelease).
    /// Returns `Ok(None)` if no non-draft releases exist.
    ///
    /// # Sources
    ///
    /// - GitHub REST API — List releases:
    ///   <https://docs.github.com/en/rest/releases/releases#list-releases>
    pub async fn get_latest_release_any(&self, owner: &str, repo: &str) -> Result<Option<Release>> {
        self.get_nth_release(owner, repo, 0, false).await
    }

    /// Fetch the previous release of **any** kind (including prereleases,
    /// but never drafts).
    ///
    /// Lists releases ordered by `created_at` descending, skips drafts, and
    /// returns the **second** non-draft release.
    /// Returns `Ok(None)` if fewer than 2 non-draft releases exist.
    ///
    /// # Sources
    ///
    /// - GitHub REST API — List releases:
    ///   <https://docs.github.com/en/rest/releases/releases#list-releases>
    pub async fn get_previous_release_any(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<Option<Release>> {
        self.get_nth_release(owner, repo, 1, false).await
    }

    /// Fetch the Nth non-draft release from the list, optionally filtering
    /// to stable-only (non-prerelease).
    ///
    /// # Arguments
    ///
    /// * `owner` - Repository owner
    /// * `repo` - Repository name
    /// * `index` - Zero-based index into the filtered list (0 = first, 1 = second)
    /// * `stable_only` - If `true`, skip prereleases in addition to drafts
    ///
    /// # Sources
    ///
    /// - GitHub REST API — List releases (ordered by `created_at` desc):
    ///   <https://docs.github.com/en/rest/releases/releases#list-releases>
    async fn get_nth_release(
        &self,
        owner: &str,
        repo: &str,
        index: usize,
        stable_only: bool,
    ) -> Result<Option<Release>> {
        let result = self
            .inner
            .repos(owner, repo)
            .releases()
            .list()
            .per_page(30)
            .send()
            .await;

        match result {
            Ok(page) => Ok(Self::select_nth_release(&page.items, index, stable_only)),
            Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Pick the `index`-th (zero-based) non-draft release from `releases`,
    /// also skipping prereleases when `stable_only`, converted to our model.
    ///
    /// `releases` is expected newest first (GitHub's list order), so index 0
    /// is the latest and index 1 the previous. Split from
    /// [`get_nth_release`](Self::get_nth_release) so the selection rules are
    /// testable without the network.
    fn select_nth_release(
        releases: &[octocrab::models::repos::Release],
        index: usize,
        stable_only: bool,
    ) -> Option<Release> {
        releases
            .iter()
            .filter(|r| !r.draft)
            .filter(|r| !stable_only || !r.prerelease)
            .nth(index)
            .map(Self::convert_release)
    }

    /// Convert an octocrab `Release` model into our simplified `Release`.
    ///
    /// # Sources
    ///
    /// - octocrab `Release` model:
    ///   <https://docs.rs/octocrab/0.55/octocrab/models/repos/struct.Release.html>
    fn convert_release(release: &octocrab::models::repos::Release) -> Release {
        let assets = release
            .assets
            .iter()
            .map(|a| ReleaseAsset {
                id: a.id.into_inner(),
                name: a.name.clone(),
                size: a.size as u64,
                download_url: a.browser_download_url.to_string(),
                content_type: a.content_type.clone(),
            })
            .collect();

        Release {
            id: release.id.into_inner(),
            tag_name: release.tag_name.clone(),
            name: release.name.clone().unwrap_or_default(),
            prerelease: release.prerelease,
            draft: release.draft,
            assets,
            html_url: Some(release.html_url.to_string()),
        }
    }

    /// Download a release asset's bytes.
    ///
    /// Uses the browser download URL for public repos. For private repos,
    /// sends an authenticated request to the API asset endpoint with the
    /// `application/octet-stream` accept header, which GitHub redirects
    /// to a signed download URL.
    pub async fn download_release_asset(
        &self,
        owner: &str,
        repo: &str,
        asset: &ReleaseAsset,
    ) -> Result<Vec<u8>> {
        // Use the API endpoint which works for both public and private repos
        // when authenticated. GitHub returns a 302 redirect to the actual download.
        let url = format!(
            "https://api.github.com/repos/{owner}/{repo}/releases/assets/{asset_id}",
            asset_id = asset.id
        );

        let client = reqwest::Client::new();
        let mut request = client
            .get(&url)
            .header("Accept", "application/octet-stream")
            .header("User-Agent", "apvm");

        // Add auth token if the octocrab client was created with one
        if let Some(token) = self.token.as_deref() {
            request = request.header("Authorization", format!("Bearer {token}"));
        }

        asset_bytes(request, &asset.name).await
    }
}

/// Download a single release asset, taking all data by ownership.
///
/// This standalone function satisfies the `Send + 'static` bound required
/// by [`tokio::task::JoinSet::spawn`], enabling true parallel downloads
/// across tokio worker threads.
///
/// Returns a tuple of `(asset_name, bytes)` on success.
///
/// # Sources
/// - [`tokio::task::JoinSet::spawn`](https://docs.rs/tokio/1.49.0/tokio/task/struct.JoinSet.html#method.spawn)
///   requires `F: Future<Output = T> + Send + 'static`.
/// - [`reqwest::Client::get`](https://docs.rs/reqwest/0.13.2/reqwest/struct.Client.html#method.get)
///   for building the HTTP request.
pub async fn download_asset_owned(
    token: Option<String>,
    owner: String,
    repo: String,
    asset: ReleaseAsset,
) -> Result<(String, Vec<u8>)> {
    let url = format!(
        "https://api.github.com/repos/{owner}/{repo}/releases/assets/{asset_id}",
        asset_id = asset.id
    );

    let client = reqwest::Client::new();
    let mut request = client
        .get(&url)
        .header("Accept", "application/octet-stream")
        .header("User-Agent", "apvm");

    if let Some(ref token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }

    let bytes = asset_bytes(request, &asset.name).await?;
    Ok((asset.name, bytes))
}

/// Send `request`, for the release asset `name`, and read the whole answer.
///
/// # Errors
///
/// [`Error::Build`], naming the asset: no answer, an HTTP error, or an answer
/// cut half way.
async fn asset_bytes(request: reqwest::RequestBuilder, name: &str) -> Result<Vec<u8>> {
    let response = request.send().await.map_err(|e| {
        let e = without_query(e);
        Error::Build(format!("Failed to request asset '{name}': {e}"))
    })?;

    if !response.status().is_success() {
        return Err(Error::Build(format!(
            "Failed to download asset '{name}': HTTP {}",
            response.status()
        )));
    }

    let bytes = response.bytes().await.map_err(|e| {
        let e = without_query(e);
        Error::Build(format!("Failed to read asset '{name}': {e}"))
    })?;
    Ok(bytes.to_vec())
}

/// `error` without the query of its URL: GitHub redirects a download to a long
/// signed URL, and the rest still tells which host failed.
///
/// Needed before there is an answer too: a failed redirect (a loop, a scheme
/// that is not allowed) names the URL it led to.
fn without_query(mut error: reqwest::Error) -> reqwest::Error {
    if let Some(url) = error.url_mut() {
        url.set_query(None);
    }
    error
}

/// Whether `sha` (as the commits API returned it) is the commit `reference`
/// abbreviates: a real match always starts with the (hex) input, compared
/// case-insensitively — the API answers an upper-case SHA in lower case.
///
/// # Arguments
///
/// * `reference` - What was looked up
/// * `sha` - The full SHA the API resolved it to
fn names_commit(reference: &str, sha: &str) -> bool {
    sha.to_ascii_lowercase()
        .starts_with(&reference.to_ascii_lowercase())
}

/// Whether `error` is GitHub's HTTP 404: the resource does not exist (or,
/// for a private repository, is not visible to the token).
///
/// # Arguments
///
/// * `error` - An error of a GitHub API call
pub(crate) fn is_not_found(error: &Error) -> bool {
    matches!(
        error,
        Error::GitHub(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404
    )
}

/// Whether `name` holds a character that hides or reorders text on a
/// terminal: any control character (C0 or C1) or a Unicode bidirectional
/// format character (marks, embeddings, overrides, isolates).
///
/// # Arguments
///
/// * `name` - Text from GitHub, e.g. a branch name
fn has_hidden_chars(name: &str) -> bool {
    name.chars().any(|c| {
        c.is_control()
            || matches!(
                u32::from(c),
                0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
            )
    })
}

/// Map octocrab's repository payload onto [`RepoMeta`], failing closed:
/// a missing `full_name`, `private` or `default_branch`, a `full_name`
/// [`GitHubRepo::parse`] refuses, or a `default_branch` that is not a valid
/// branch name ([`is_ref_name`]) or holds a control or bidirectional
/// format character ([`has_hidden_chars`]) is an [`Error::Git`]. Pure (no
/// I/O).
///
/// # Arguments
///
/// * `found` - The payload GitHub returned
/// * `asked` - The repository that was requested (named in errors)
fn repo_meta_from(found: octocrab::models::Repository, asked: &GitHubRepo) -> Result<RepoMeta> {
    let unexpected = |what: String| {
        Error::Git(format!(
            "Unexpected GitHub answer for repository '{asked}': {what}"
        ))
    };
    let full_name = found
        .full_name
        .ok_or_else(|| unexpected("no full_name".into()))?;
    let full_name =
        GitHubRepo::parse(&full_name).map_err(|e| unexpected(format!("full_name: {e}")))?;
    let private = found
        .private
        .ok_or_else(|| unexpected("no private flag".into()))?;
    let default_branch = found
        .default_branch
        .ok_or_else(|| unexpected("no default_branch".into()))?;
    if !is_ref_name(&default_branch) || has_hidden_chars(&default_branch) {
        return Err(unexpected(format!(
            "default_branch '{}' is not a valid branch name",
            apvm_sites::printable_clipped(&default_branch)
        )));
    }
    Ok(RepoMeta {
        full_name,
        private,
        default_branch,
    })
}

/// Map octocrab's pull request payload onto apvm's [`PullRequest`].
///
/// Pure (no I/O), so the fork-awareness mapping is unit-testable from a JSON
/// payload.
///
/// # Arguments
///
/// * `pr` - The payload GitHub returned
/// * `owner`, `repo` - The base repository the PR was requested from
/// * `number` - The requested PR number
fn pull_request_from(
    pr: octocrab::models::pulls::PullRequest,
    owner: &str,
    repo: &str,
    number: u64,
) -> PullRequest {
    let head_repo = pr.head.repo.as_ref();
    let is_cross_repository = cross_repository(
        head_repo.map(|r| r.id.into_inner()),
        pr.base.repo.as_ref().map(|r| r.id.into_inner()),
    );
    PullRequest {
        number,
        title: pr.title.unwrap_or_default(),
        base_branch: pr.base.ref_field.clone(),
        head_branch: pr.head.ref_field.clone(),
        // `head.sha` is a required field on GitHub's PR payload (octocrab
        // types it as a non-optional String); wrapped in `Some` to keep the
        // model tolerant of a future absent value.
        head_sha: Some(pr.head.sha.clone()),
        owner: owner.to_string(),
        repo: repo.to_string(),
        html_url: pr.html_url.map(|url| url.to_string()),
        head_label: pr.head.label.clone(),
        head_repo_full_name: head_repo.and_then(|r| r.full_name.clone()),
        is_cross_repository,
    }
}

/// The error of a failed [`GitHubClient::get_pull_request`], worded
/// `Failed to fetch PR #N: <cause>` (as `apvm build` has always shown it):
/// [`Error::RefNotFound`] when GitHub answered 404 (no such PR, the user's
/// to fix), else [`Error::Git`] (network, auth, rate limit, outage).
///
/// # Arguments
///
/// * `pr_number` - The PR that was fetched
/// * `error` - Why the fetch failed
pub(crate) fn pr_fetch_error(pr_number: u64, error: &Error) -> Error {
    let message = format!("Failed to fetch PR #{pr_number}: {error}");
    if is_not_found(error) {
        Error::RefNotFound(message)
    } else {
        Error::Git(message)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Answer, FakeGitHub};
    use super::*;

    /// The answer that sends a client to `location`.
    fn redirect_to(location: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    /// A local server that gives each client the next of `answers`, then
    /// closes. Returns its address.
    fn answering_server(answers: Vec<String>) -> String {
        use std::io::{BufRead, BufReader, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a local port");
        let address = listener.local_addr().expect("its address").to_string();
        std::thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = listener.accept().expect("a client");
                let request = BufReader::new(&stream).lines();
                let headers = request.map_while(std::result::Result::ok);
                headers.take_while(|line| !line.is_empty()).for_each(drop);
                stream.write_all(answer.as_bytes()).expect("answer");
            }
        });
        address
    }

    /// [`asset_bytes`] of the asset `a.zip` from an [`answering_server`],
    /// and its address.
    async fn requested(answers: Vec<String>) -> (Result<Vec<u8>>, String) {
        let address = answering_server(answers);
        let client = reqwest::Client::builder().no_proxy().build();
        let request = client.expect("a client").get(format!("http://{address}/"));
        (asset_bytes(request, "a.zip").await, address)
    }

    /// [`requested`], sent to a signed URL of the same server that gives
    /// `answer`.
    async fn downloaded(answer: &str) -> (Result<Vec<u8>>, String) {
        requested(vec![redirect_to("/file?sig=SIGNED"), answer.to_string()]).await
    }

    #[tokio::test]
    async fn a_failed_redirect_of_an_asset_does_not_show_its_signed_url() {
        // More redirects than reqwest follows, then a scheme it refuses.
        let looping = vec![redirect_to("/file?sig=SIGNED"); 20];
        let (looped, address) = requested(looping).await;
        let elsewhere = vec![redirect_to("ftp://127.0.0.1/file?sig=SIGNED")];
        let (refused, _) = requested(elsewhere).await;
        let looped_url = format!("http://{address}/file");
        for (failed, kind, url) in [
            (looped, "error following redirect", looped_url.as_str()),
            (refused, "builder error", "ftp://127.0.0.1/file"),
        ] {
            let error = failed.expect_err("a failed redirect").to_string();
            let expected = format!("Failed to request asset 'a.zip': {kind} for url ({url})");
            assert!(error.ends_with(&expected), "{error}");
        }
    }

    #[tokio::test]
    async fn an_asset_is_downloaded_whole_or_refused_without_its_signed_url() {
        let (whole, _) = downloaded("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nzip").await;
        assert_eq!(whole.expect("downloaded"), b"zip");

        let (refused, _) = downloaded("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
        let expected = "Failed to download asset 'a.zip': HTTP 403 Forbidden";
        let error = refused.expect_err("refused").to_string();
        assert!(error.ends_with(expected), "{error}");

        // Cut half way: what failed is told, without the signature.
        let (cut, address) = downloaded("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nzip").await;
        let error = cut.expect_err("cut").to_string();
        assert!(
            error.contains("Failed to read asset 'a.zip': error "),
            "{error}"
        );
        let url = format!(" for url (http://{address}/file)");
        assert!(error.ends_with(&url), "{error}");
    }

    /// An octocrab PR payload with only the fields GitHub always sends plus
    /// the head/base repos under test (`None` = repo omitted).
    fn pr_payload(
        label: Option<&str>,
        head_repo: Option<(u64, &str)>,
        base_repo: Option<(u64, &str)>,
    ) -> octocrab::models::pulls::PullRequest {
        let repo = |r: Option<(u64, &str)>| {
            r.map(|(id, full_name)| {
                serde_json::json!({
                    "id": id,
                    "name": full_name.rsplit('/').next(),
                    "full_name": full_name,
                    "url": format!("https://api.github.com/repos/{full_name}"),
                })
            })
        };
        let payload = serde_json::json!({
            "id": 1,
            "number": 1177,
            "url": "https://api.github.com/repos/wp-media/imagify-plugin/pulls/1177",
            "title": "Fix",
            "head": { "label": label, "ref": "develop", "sha": "a219de9", "repo": repo(head_repo) },
            "base": { "label": "wp-media:develop", "ref": "develop", "sha": "f31d733", "repo": repo(base_repo) },
        });
        serde_json::from_value(payload).expect("valid PR payload")
    }

    const BASE: Option<(u64, &str)> = Some((10, "wp-media/imagify-plugin"));

    #[test]
    fn same_repo_pr_is_not_cross_repository() {
        let pr = pull_request_from(
            pr_payload(Some("wp-media:develop"), BASE, BASE),
            "wp-media",
            "imagify-plugin",
            1177,
        );
        assert!(!pr.is_cross_repository);
        assert_eq!(pr.head_label.as_deref(), Some("wp-media:develop"));
        assert_eq!(
            pr.head_repo_full_name.as_deref(),
            Some("wp-media/imagify-plugin")
        );
        // The pre-existing fields keep their mapping.
        assert_eq!(pr.number, 1177);
        assert_eq!(pr.title, "Fix");
        assert_eq!(pr.head_branch, "develop");
        assert_eq!(pr.base_branch, "develop");
        assert_eq!(pr.head_sha.as_deref(), Some("a219de9"));
        assert_eq!(
            (pr.owner.as_str(), pr.repo.as_str()),
            ("wp-media", "imagify-plugin")
        );
    }

    #[test]
    fn fork_pr_is_cross_repository_with_its_label_and_repo() {
        let fork = Some((20, "mauroTabsSpaces/imagify-plugin"));
        let pr = pull_request_from(
            pr_payload(Some("mauroTabsSpaces:develop"), fork, BASE),
            "wp-media",
            "imagify-plugin",
            1177,
        );
        assert!(pr.is_cross_repository);
        assert_eq!(pr.head_label.as_deref(), Some("mauroTabsSpaces:develop"));
        assert_eq!(
            pr.head_repo_full_name.as_deref(),
            Some("mauroTabsSpaces/imagify-plugin")
        );
    }

    #[test]
    fn deleted_fork_is_cross_repository_and_keeps_its_label() {
        let pr = pull_request_from(
            pr_payload(Some("gone:develop"), None, BASE),
            "wp-media",
            "imagify-plugin",
            1177,
        );
        assert!(pr.is_cross_repository);
        assert_eq!(pr.head_label.as_deref(), Some("gone:develop"));
        assert_eq!(pr.head_repo_full_name, None);
    }

    #[test]
    fn missing_base_repo_fails_closed_to_cross_repository() {
        let pr = pull_request_from(pr_payload(None, BASE, None), "o", "r", 1);
        assert!(pr.is_cross_repository);
        assert_eq!(pr.head_label, None);
    }

    #[test]
    fn names_commit_rejects_a_branch_or_tag_the_api_resolved() {
        let tip = "0123456789abcdef0123456789abcdef01234567";
        // `deadbeef` named a branch whose tip is `0123…`: not a commit.
        assert!(!names_commit("deadbeef", tip));
        assert!(!names_commit("develop", tip));
        // A real (case-insensitive) abbreviation or the full SHA is kept.
        assert!(names_commit("0123456", tip));
        assert!(names_commit("0123456789ABCDEF", tip));
        assert!(names_commit(tip, tip));
    }

    /// An octocrab release as GitHub's REST API returns it (fields the model
    /// treats as optional are omitted), with one asset.
    fn api_release(id: u64, tag: &str, draft: bool, prerelease: bool) -> serde_json::Value {
        serde_json::json!({
            "url": format!("https://api.github.com/repos/o/r/releases/{id}"),
            "html_url": format!("https://github.com/o/r/releases/tag/{tag}"),
            "assets_url": format!("https://api.github.com/repos/o/r/releases/{id}/assets"),
            "upload_url": "https://uploads.github.com/repos/o/r/releases/1/assets{?name,label}",
            "id": id,
            "node_id": "RE_x",
            "tag_name": tag,
            "target_commitish": "main",
            "name": format!("Release {tag}"),
            "draft": draft,
            "prerelease": prerelease,
            "assets": [{
                "url": "https://api.github.com/repos/o/r/releases/assets/77",
                "browser_download_url": format!("https://github.com/o/r/releases/download/{tag}/plugin.zip"),
                "id": 77,
                "node_id": "RA_x",
                "name": "plugin.zip",
                "state": "uploaded",
                "content_type": "application/zip",
                "size": 2048,
                "download_count": 3,
                "created_at": "2025-01-01T00:00:00Z",
                "updated_at": "2025-01-01T00:00:00Z"
            }]
        })
    }

    /// Deserialize [`api_release`] into octocrab's model.
    fn release(
        id: u64,
        tag: &str,
        draft: bool,
        prerelease: bool,
    ) -> octocrab::models::repos::Release {
        serde_json::from_value(api_release(id, tag, draft, prerelease)).unwrap()
    }

    #[test]
    fn convert_release_maps_every_field() {
        let converted = GitHubClient::convert_release(&release(42, "v1.2.3", false, true));

        assert_eq!(converted.id, 42);
        assert_eq!(converted.tag_name, "v1.2.3");
        assert_eq!(converted.name, "Release v1.2.3");
        assert!(converted.prerelease);
        assert!(!converted.draft);
        assert_eq!(
            converted.html_url.as_deref(),
            Some("https://github.com/o/r/releases/tag/v1.2.3")
        );
        assert_eq!(converted.assets.len(), 1);
        let asset = &converted.assets[0];
        // The asset id drives the download URL, so it must survive conversion.
        assert_eq!(asset.id, 77);
        assert_eq!(asset.name, "plugin.zip");
        assert_eq!(asset.size, 2048);
        assert_eq!(asset.content_type, "application/zip");
        assert_eq!(
            asset.download_url,
            "https://github.com/o/r/releases/download/v1.2.3/plugin.zip"
        );
    }

    #[test]
    fn convert_release_defaults_a_missing_name_to_empty() {
        let mut json = api_release(1, "v1", false, false);
        json["name"] = serde_json::Value::Null;
        let release: octocrab::models::repos::Release = serde_json::from_value(json).unwrap();

        assert_eq!(GitHubClient::convert_release(&release).name, "");
    }

    #[test]
    fn select_nth_release_never_picks_drafts_and_honors_stable_only() {
        // Newest first, as GitHub lists them.
        let releases = [
            release(5, "v3.0.0-draft", true, false),
            release(4, "v3.0.0-rc1", false, true),
            release(3, "v2.1.0", false, false),
            release(2, "v2.1.0-beta", false, true),
            release(1, "v2.0.0", false, false),
        ];
        let tag = |index, stable_only| {
            GitHubClient::select_nth_release(&releases, index, stable_only).map(|r| r.tag_name)
        };

        // release:latest / release:previous-latest
        assert_eq!(tag(0, false).as_deref(), Some("v3.0.0-rc1"));
        assert_eq!(tag(1, false).as_deref(), Some("v2.1.0"));
        // release:latest-stable / release:previous-stable
        assert_eq!(tag(0, true).as_deref(), Some("v2.1.0"));
        assert_eq!(tag(1, true).as_deref(), Some("v2.0.0"));
        // Not enough matching releases.
        assert_eq!(tag(2, true), None);
        assert!(GitHubClient::select_nth_release(&[], 0, false).is_none());
    }

    /// A missing PR (404) is `RefNotFound`; an outage, a refused token or
    /// a rate limit is `Git`. Both keep `apvm build`'s wording.
    #[tokio::test]
    async fn a_missing_pr_is_typed_and_other_failures_stay_git() {
        for (status, missing) in [(404, true), (500, false), (401, false), (403, false)] {
            let client = super::super::fake::client_answering(status);
            let error = client
                .get_pull_request("o", "r", 7)
                .await
                .expect_err("the fake GitHub fails");
            assert_eq!(is_not_found(&error), missing, "{status}: {error:?}");
            let typed = pr_fetch_error(7, &error);
            assert_eq!(
                matches!(typed, Error::RefNotFound(_)),
                missing,
                "{status}: {typed:?}"
            );
            assert!(matches!(typed, Error::RefNotFound(_) | Error::Git(_)));
            assert_eq!(
                typed.to_string(),
                format!("Git error: Failed to fetch PR #7: {error}")
            );
            // The fake's answer reached octocrab's parser (not a transport
            // failure): its status is the one served.
            assert!(
                format!("{error:?}").contains(&format!("fake status {status}")),
                "{error:?}"
            );
        }
        // Not a GitHub answer at all.
        assert!(!is_not_found(&Error::Git("x".into())));
    }

    /// GitHub's "Get a repository" answer with only the fields octocrab
    /// requires (`id`, `name`, `url`) plus the ones under test (`None` =
    /// omitted).
    fn repo_json(
        full_name: Option<&str>,
        private: Option<bool>,
        default_branch: Option<&str>,
    ) -> String {
        let mut json = serde_json::json!({
            "id": 1,
            "name": "r",
            "url": "https://api.github.com/repos/o/r",
        });
        if let Some(full_name) = full_name {
            json["full_name"] = full_name.into();
        }
        if let Some(private) = private {
            json["private"] = private.into();
        }
        if let Some(default_branch) = default_branch {
            json["default_branch"] = default_branch.into();
        }
        json.to_string()
    }

    /// `input` parsed, for tests.
    fn github_repo(input: &str) -> GitHubRepo {
        GitHubRepo::parse(input).expect("a valid repository")
    }

    /// What `get_repository("o/r")` returns when GitHub answers
    /// `/repos/o/r` with `status` and `body`.
    async fn lookup(status: u16, body: &str) -> Result<Option<RepoMeta>> {
        let client = super::super::fake::client_routes(&[("/repos/o/r", status, body)]);
        client.get_repository(&github_repo("o/r")).await
    }

    #[tokio::test]
    async fn get_repository_maps_a_found_repository() {
        for private in [true, false] {
            let body = repo_json(Some("O/R"), Some(private), Some("main"));
            let meta = lookup(200, &body).await.expect("found").expect("Some");
            assert_eq!(
                meta,
                RepoMeta {
                    full_name: github_repo("O/R"),
                    private,
                    default_branch: "main".into(),
                }
            );
        }
    }

    /// The canonical name is GitHub's, not the typed one (a transfer or a
    /// rename answers with the new name).
    #[tokio::test]
    async fn get_repository_keeps_the_canonical_full_name() {
        let body = repo_json(Some("New-Owner/new.name"), Some(false), Some("trunk/x"));
        let meta = lookup(200, &body).await.expect("found").expect("Some");
        assert_eq!(meta.full_name.full_name(), "New-Owner/new.name");
        assert_eq!(meta.default_branch, "trunk/x");
    }

    #[tokio::test]
    async fn get_repository_is_none_only_for_404() {
        assert_eq!(
            lookup(404, r#"{"message":"Not Found"}"#).await.expect("ok"),
            None
        );
        // No route for `/repos/x/y`: the fake answers 404 too.
        let client = super::super::fake::client_routes(&[]);
        let missing = client.get_repository(&github_repo("x/y")).await;
        assert_eq!(missing.expect("ok"), None);
    }

    #[tokio::test]
    async fn get_repository_propagates_other_statuses_with_githubs_message() {
        for (status, reason) in [
            (401, "401 Unauthorized"),
            (403, "403 Forbidden"),
            (500, "500 Internal Server Error"),
        ] {
            let body = format!(r#"{{"message":"answer {status}"}}"#);
            let error = lookup(status, &body).await.expect_err("an error");
            assert!(matches!(error, Error::GitHub(_)), "{status}: {error:?}");
            assert!(!is_not_found(&error), "{status}");
            assert_eq!(
                error.to_string(),
                format!("GitHub API error: {reason}: answer {status}")
            );
        }
    }

    /// A non-JSON error body (an HTML 502 page) becomes octocrab's whole
    /// message: it is cut to 200 characters, then escaped.
    #[tokio::test]
    async fn a_huge_non_json_error_body_is_cut_and_escaped() {
        let page = format!("<html>\u{1b}[2J{}</html>", "x".repeat(5_000));
        let error = lookup(502, &page).await.expect_err("an error");
        let kept = format!("<html>\\u{{1b}}[2J{}…", "x".repeat(200 - 6 - 4));
        assert_eq!(
            error.to_string(),
            format!("GitHub API error: 502 Bad Gateway: {kept}")
        );
    }

    /// GitHub's message comes from the server: control characters in it
    /// are escaped.
    #[tokio::test]
    async fn githubs_message_is_shown_escaped() {
        let error = lookup(403, r#"{"message":"no\u001b[2J"}"#)
            .await
            .expect_err("an error");
        assert_eq!(
            error.to_string(),
            "GitHub API error: 403 Forbidden: no\\u{1b}[2J"
        );
    }

    #[tokio::test]
    async fn get_repository_fails_closed_on_a_missing_field() {
        for (body, missing) in [
            (repo_json(None, Some(true), Some("main")), "no full_name"),
            (
                repo_json(Some("o/r"), None, Some("main")),
                "no private flag",
            ),
            (
                repo_json(Some("o/r"), Some(true), None),
                "no default_branch",
            ),
        ] {
            let error = lookup(200, &body).await.expect_err("fails closed");
            assert_eq!(
                error.to_string(),
                format!("Git error: Unexpected GitHub answer for repository 'o/r': {missing}")
            );
        }
    }

    #[tokio::test]
    async fn get_repository_refuses_an_invalid_full_name_or_branch() {
        for (full_name, default_branch, expected) in [
            ("o/r/x", "main", "full_name: Invalid repository 'o/r/x'"),
            (
                "https://github.com/o/r",
                "main",
                "full_name: Invalid repository",
            ),
            (
                "o\\u001b/r",
                "main",
                "full_name: Invalid repository 'o\\u{1b}/r'",
            ),
            (
                "o/r",
                "-x",
                "default_branch '-x' is not a valid branch name",
            ),
            ("o/r", "", "default_branch '' is not a valid branch name"),
            (
                "o/r",
                "a\\u001bb",
                "default_branch 'a\\u{1b}b' is not a valid",
            ),
        ] {
            // `full_name`/`default_branch` are spliced raw into JSON so the
            // `\u001b` escapes reach the parser as a control character.
            let body = format!(
                r#"{{"id":1,"name":"r","url":"https://api.github.com/repos/o/r","full_name":"{full_name}","private":false,"default_branch":"{default_branch}"}}"#
            );
            let error = lookup(200, &body).await.expect_err("refused");
            assert!(matches!(error, Error::Git(_)), "{error:?}");
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn a_default_branch_with_hidden_characters_is_refused() {
        // Valid git branch names, but they hide or reorder text when shown.
        for (raw, shown) in [
            ("a\\u202eb", "a\\u{202e}b"),
            ("a\\u2066b", "a\\u{2066}b"),
            ("a\\u200fb", "a\\u{200f}b"),
            ("a\\u0085b", "a\\u{85}b"),
        ] {
            let body = format!(
                r#"{{"id":1,"name":"r","url":"https://api.github.com/repos/o/r","full_name":"o/r","private":false,"default_branch":"{raw}"}}"#
            );
            let error = lookup(200, &body).await.expect_err("refused");
            assert!(matches!(error, Error::Git(_)), "{error:?}");
            assert!(
                error.to_string().contains(&format!(
                    "default_branch '{shown}' is not a valid branch name"
                )),
                "{error}"
            );
        }
        // Control: non-ASCII letters stay valid.
        let body = r#"{"id":1,"name":"r","url":"https://api.github.com/repos/o/r","full_name":"o/r","private":false,"default_branch":"café"}"#;
        assert!(lookup(200, body).await.expect("ok").is_some());
    }

    #[test]
    fn hidden_characters_are_controls_and_bidi_formats_only() {
        for c in [
            '\u{1b}', '\u{85}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}', '\u{61c}',
            '\u{200e}', '\u{200f}',
        ] {
            assert!(has_hidden_chars(&format!("x{c}y")), "{c:?}");
        }
        for name in ["develop", "feature/é", "中文", "a-b_c.d"] {
            assert!(!has_hidden_chars(name), "{name}");
        }
    }

    #[tokio::test]
    async fn token_is_kept_only_for_authenticated_clients() {
        // Building an octocrab client needs a Tokio reactor but no network.
        let authed = GitHubClient::new("ghp_secret").unwrap();
        let anonymous = GitHubClient::anonymous().unwrap();

        assert_eq!(authed.token().as_deref(), Some("ghp_secret"));
        assert_eq!(anonymous.token(), None);
    }

    /// Look `o/r` up with `client`. The fakes answer "not found" in the end,
    /// so any other outcome is a failure of the test itself.
    async fn look_up_repository(client: &GitHubClient) {
        let repo = GitHubRepo::parse("o/r").expect("a repository");
        let found = client.get_repository(&repo).await.expect("an answer");
        assert_eq!(found, None);
    }

    #[tokio::test]
    async fn a_token_is_sent_once_with_a_call_and_none_without_one() {
        for (token, sent) in [(Some("fakekey1"), vec!["Bearer fakekey1"]), (None, vec![])] {
            let github = FakeGitHub::start(|_| Answer::error(404));
            let client = match token {
                Some(token) => GitHubClient::new_at(token, github.url()),
                None => GitHubClient::anonymous_at(github.url()),
            };
            look_up_repository(&client.expect("a client")).await;
            assert_eq!(github.authorizations(), [sent]);
        }
    }

    /// A renamed private repository is only found if the token goes along.
    #[tokio::test]
    async fn a_redirect_within_github_keeps_the_token() {
        let github = FakeGitHub::start(|target| match target {
            "/repos/o/r" => Answer::redirect("/repositories/1"),
            _ => Answer::error(404),
        });
        let client = GitHubClient::new_at("fakekey1", github.url()).expect("a client");
        look_up_repository(&client).await;
        assert_eq!(
            github.authorizations(),
            [["Bearer fakekey1"], ["Bearer fakekey1"]]
        );
    }

    #[tokio::test]
    async fn a_redirect_to_another_server_does_not_get_the_token() {
        // Another port of the same address is another server.
        let other = FakeGitHub::start(|_| Answer::error(404));
        let location = format!("{}elsewhere", other.url());
        let github = FakeGitHub::start(move |_| Answer::redirect(&location));
        let client = GitHubClient::new_at("fakekey1", github.url()).expect("a client");
        look_up_repository(&client).await;
        assert_eq!(github.authorizations(), [["Bearer fakekey1"]]);
        assert_eq!(other.authorizations(), [Vec::<String>::new()]);
    }

    /// The message of the error `created` must be; checks that it is
    /// [`Error::Config`] and holds no part of `SECRET`.
    fn refusal(created: Result<GitHubClient>) -> String {
        let error = created.err().expect("an unusable token");
        assert!(matches!(error, Error::Config(_)), "{error:?}");
        for shown in [error.to_string(), format!("{error:?}")] {
            assert!(!shown.contains("SECRET"), "{shown}");
        }
        error.to_string()
    }

    #[test]
    fn a_token_that_cannot_be_sent_is_an_error_that_says_why() {
        // No runtime: these are refused before octocrab, which needs one.
        let line_break = "it contains a line break (does it come from a file with Windows \
                          line endings?)";
        let control = "it contains a control character";
        let non_ascii = "it contains a non-ASCII character";
        for (token, reason) in [
            ("ghp_SECRET\r", line_break),
            ("ghp_SECRET\n", line_break),
            ("ghp_SECRET\r\nX-Injected: 1", line_break),
            ("ghp_\0SECRET", control),
            ("ghp_\u{1b}[31mSECRET", control),
            ("ghp_SECRET\u{7f}", control),
            // A tab may be sent, so it is never the reason.
            ("ghp_\tSECRET\u{7f}", control),
            ("ghp_\tSECRETé", non_ascii),
            ("ghp_SECRET\u{85}", non_ascii),
            ("\u{feff}ghp_SECRET", non_ascii),
            ("", "it is blank"),
            (" \t ", "it is blank"),
        ] {
            assert_eq!(
                refusal(GitHubClient::new(token)),
                format!("Configuration error: the GitHub token cannot be used: {reason}"),
                "{token:?}"
            );
        }
    }

    #[test]
    fn an_unusable_token_names_its_source_when_known() {
        for source in [
            TokenSource::Config,
            TokenSource::EnvGithubToken,
            TokenSource::EnvGhToken,
            TokenSource::GhAuthToken,
            TokenSource::GhConfigFile,
        ] {
            let shown = refusal(GitHubClient::from_source("ghp_SECRET\u{7f}", source));
            assert!(
                shown.contains(&format!("the GitHub token (source: {source}) cannot")),
                "{shown}"
            );
        }
    }

    #[tokio::test]
    async fn every_ascii_character_is_refused_or_accepted_by_octocrab() {
        // Would panic if octocrab refused a character `token_problem` lets by.
        let (sendable, refused): (Vec<char>, Vec<char>) =
            ('\0'..='\u{7f}').partition(|c| token_problem(&format!("x{c}x")).is_none());
        let token: String = sendable.iter().collect();
        let client = GitHubClient::from_source(&token, TokenSource::Config).expect("a client");
        assert_eq!(client.token(), Some(token));
        // Tab aside, exactly the control characters.
        assert!(refused.iter().all(char::is_ascii_control), "{refused:?}");
        assert_eq!(refused.len(), 32);
    }
}
