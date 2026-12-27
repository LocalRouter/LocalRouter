//! Skill sources client
//!
//! Lists a GitHub repository with one git trees request, which names every
//! file of every skill in it (a few requests, if the repository is too large
//! for that). Reads the files via raw.githubusercontent.com.

use crate::types::{
    tokenize_name, MarketplaceCache, MarketplaceError, SkillFileInfo, SkillFilePreview,
    SkillListing,
};
use futures::StreamExt;
use lr_config::MarketplaceSkillSource;
use parking_lot::RwLock;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Type alias for the in-memory skill listings cache
type SkillMemoryCache = HashMap<String, (Instant, Vec<SkillListing>)>;

// Bound downloads even when a server omits or understates Content-Length.
/// Most bytes one downloaded skill file may hold.
const MAX_SKILL_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Most bytes one skill install may download in total.
const MAX_SKILL_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
/// Most bytes of a skill file that a preview shows.
const MAX_SKILL_PREVIEW_BYTES: usize = 256 * 1024;
/// Most files one skill may list besides `SKILL.md`. Each is a separate
/// request, so this also bounds the requests one install can make.
const MAX_SKILL_FILES: usize = 1000;
/// Deepest file path in a skill, in components.
const MAX_SKILL_PATH_DEPTH: usize = 32;
/// Longest file path in a skill, in bytes.
const MAX_SKILL_PATH_BYTES: usize = 1024;
/// Longest single path component, in bytes (the limit of common filesystems).
const MAX_SKILL_COMPONENT_BYTES: usize = 255;

/// `SKILL.md` files of a source read at the same time. A source can have
/// thousands of skills.
const CONCURRENT_READS: usize = 8;

const GITHUB_API: &str = "https://api.github.com";
const GITHUB_RAW: &str = "https://raw.githubusercontent.com";

/// Skill sources client
pub struct SkillSourcesClient {
    http_client: reqwest::Client,
    /// Where the GitHub API answers
    api_base: String,
    /// Where the files of GitHub repositories are read
    raw_base: String,
    sources: Arc<RwLock<Vec<MarketplaceSkillSource>>>,
    /// In-memory cache for current session: source_url -> (timestamp, listings)
    memory_cache: Arc<RwLock<SkillMemoryCache>>,
}

impl SkillSourcesClient {
    /// A client that asks the test server at `base` instead of GitHub, and
    /// never through a proxy.
    #[cfg(test)]
    pub(crate) fn for_tests(base: &str) -> Self {
        Self {
            http_client: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base: base.to_string(),
            raw_base: format!("{base}/raw"),
            ..Default::default()
        }
    }

    /// Create a new skill sources client
    pub fn new(sources: Vec<MarketplaceSkillSource>) -> Self {
        Self {
            http_client: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .user_agent("LocalRouter/1.0")
                .build()
                .expect("Failed to create HTTP client"),
            api_base: GITHUB_API.to_string(),
            raw_base: GITHUB_RAW.to_string(),
            sources: Arc::new(RwLock::new(sources)),
            memory_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Update the skill sources
    pub fn set_sources(&self, sources: Vec<MarketplaceSkillSource>) {
        *self.sources.write() = sources;
        // Clear memory cache when sources change
        self.memory_cache.write().clear();
    }

    /// Search for skills (for backward compatibility - doesn't use persistent cache)
    pub async fn search(
        &self,
        query: Option<&str>,
        source_filter: Option<&str>,
    ) -> Result<Vec<SkillListing>, MarketplaceError> {
        let sources = self.sources.read().clone();
        let mut all_skills = Vec::new();
        let mut failure = None;

        for source in &sources {
            // Skip if source filter doesn't match
            if let Some(filter) = source_filter {
                if !source.label.to_lowercase().contains(&filter.to_lowercase()) {
                    continue;
                }
            }

            // Fetch skills from this source
            match self.fetch_skills_from_source(source).await {
                Ok(fetched) => {
                    all_skills.extend(fetched.skills);
                }
                Err(e) => {
                    warn!("Failed to fetch skills from {}: {}", source.label, e);
                    failure = Some(e);
                }
            }
        }
        Self::check_any_source_answered(&all_skills, failure)?;

        // Filter by query if provided
        Self::filter_skills(&mut all_skills, query);

        Ok(all_skills)
    }

    /// Search for skills using persistent cache
    pub async fn search_with_cache<F>(
        &self,
        query: Option<&str>,
        source_filter: Option<&str>,
        cache: &RwLock<MarketplaceCache>,
        save_cache: F,
    ) -> Result<Vec<SkillListing>, MarketplaceError>
    where
        F: Fn(),
    {
        let sources = self.sources.read().clone();
        let mut all_skills = Vec::new();
        let mut failure = None;

        for source in &sources {
            // Skip if source filter doesn't match
            if let Some(filter) = source_filter {
                if !source.label.to_lowercase().contains(&filter.to_lowercase()) {
                    continue;
                }
            }

            let cache_key = source.repo_url.clone();

            // Check persistent cache first
            {
                let cache_guard = cache.read();
                if let Some(cached) = cache_guard.get_skills(&cache_key) {
                    debug!("Using cached skills for {}", source.label);
                    all_skills.extend(cached.clone());
                    continue;
                }
            }

            // Fetch skills from this source
            match self.fetch_skills_from_source(source).await {
                Ok(fetched) => {
                    if fetched.complete {
                        {
                            let mut cache_guard = cache.write();
                            cache_guard.cache_skills(cache_key, fetched.skills.clone());
                        }
                        save_cache();
                    }
                    all_skills.extend(fetched.skills);
                }
                Err(e) => {
                    warn!("Failed to fetch skills from {}: {}", source.label, e);
                    failure = Some(e);
                }
            }
        }
        Self::check_any_source_answered(&all_skills, failure)?;

        // Filter by query if provided
        Self::filter_skills(&mut all_skills, query);

        Ok(all_skills)
    }

    /// Search for skills bypassing cache (force refresh)
    pub async fn search_fresh<F>(
        &self,
        query: Option<&str>,
        source_filter: Option<&str>,
        cache: &RwLock<MarketplaceCache>,
        save_cache: F,
    ) -> Result<Vec<SkillListing>, MarketplaceError>
    where
        F: Fn(),
    {
        let sources = self.sources.read().clone();
        let mut all_skills = Vec::new();
        let mut failure = None;

        for source in &sources {
            // Skip if source filter doesn't match
            if let Some(filter) = source_filter {
                if !source.label.to_lowercase().contains(&filter.to_lowercase()) {
                    continue;
                }
            }

            let cache_key = source.repo_url.clone();

            // Fetch skills from this source
            match self.fetch_skills_from_source(source).await {
                Ok(fetched) => {
                    if fetched.complete {
                        {
                            let mut cache_guard = cache.write();
                            cache_guard.cache_skills(cache_key, fetched.skills.clone());
                        }
                        save_cache();
                    }
                    all_skills.extend(fetched.skills);
                }
                Err(e) => {
                    warn!("Failed to fetch skills from {}: {}", source.label, e);
                    failure = Some(e);
                }
            }
        }
        Self::check_any_source_answered(&all_skills, failure)?;

        // Filter by query if provided
        Self::filter_skills(&mut all_skills, query);

        Ok(all_skills)
    }

    /// A failed source is left out of the results of the others. When there are
    /// no others, its error is the answer rather than "no skills".
    fn check_any_source_answered(
        skills: &[SkillListing],
        failure: Option<MarketplaceError>,
    ) -> Result<(), MarketplaceError> {
        match failure {
            Some(e) if skills.is_empty() => Err(e),
            _ => Ok(()),
        }
    }

    /// Filter skills by query
    fn filter_skills(skills: &mut Vec<SkillListing>, query: Option<&str>) {
        if let Some(query) = query {
            let query_lower = query.to_lowercase();
            skills.retain(|s| {
                s.name.to_lowercase().contains(&query_lower)
                    || s.description
                        .as_ref()
                        .map(|d| d.to_lowercase().contains(&query_lower))
                        .unwrap_or(false)
                    || s.tags
                        .iter()
                        .any(|t| t.to_lowercase().contains(&query_lower))
            });
        }
    }

    /// Fetch skills from a single source
    async fn fetch_skills_from_source(
        &self,
        source: &MarketplaceSkillSource,
    ) -> Result<FetchedSkills, MarketplaceError> {
        info!(
            "Fetching skills from {} (path: {}, branch: {})",
            source.repo_url, source.path, source.branch
        );
        let root = source.path.trim_matches('/');
        let tree = self
            .fetch_tree(&source.repo_url, &source.branch, root)
            .await?;

        if tree.files_below(root).next().is_none() {
            return Err(MarketplaceError::SkillSourceError(format!(
                "{} has no folder '{}'",
                source.repo_url, source.path
            )));
        }

        // Every folder directly below the source's path that has a SKILL.md.
        let skill_dirs = tree.files_below(root).filter_map(|path| {
            let dir = path.strip_suffix("/SKILL.md")?;
            (!dir.contains('/')).then_some(dir)
        });

        let mut fetched = FetchedSkills {
            skills: Vec::new(),
            complete: true,
        };
        let reads: Vec<_> = skill_dirs
            .map(|dir| {
                let read = self.fetch_skill(source, &tree, root, dir);
                async move { (dir, read.await) }
            })
            .collect();
        let mut reads = futures::stream::iter(reads).buffered(CONCURRENT_READS);
        while let Some((skill_dir, skill)) = reads.next().await {
            match skill {
                Ok(skill) => fetched.skills.push(skill),
                Err(MarketplaceError::ParseError(e)) => {
                    debug!(
                        "Directory {} doesn't appear to be a skill: {}",
                        skill_dir, e
                    );
                }
                Err(e) => {
                    warn!("Failed to read {}/SKILL.md: {}", skill_dir, e);
                    fetched.complete = false;
                }
            }
        }

        info!(
            "Found {} skills from {}",
            fetched.skills.len(),
            source.label
        );

        Ok(fetched)
    }

    /// Fetch the listing of one skill folder of a repository
    async fn fetch_skill(
        &self,
        source: &MarketplaceSkillSource,
        tree: &RepositoryTree,
        root: &str,
        skill_dir: &str,
    ) -> Result<SkillListing, MarketplaceError> {
        let skill_path = if root.is_empty() {
            skill_dir.to_string()
        } else {
            format!("{root}/{skill_dir}")
        };
        let (owner, repo) = parse_github_url(&source.repo_url)?;
        let skill_md_url = format!(
            "{}/{}/{}/{}/{}/SKILL.md",
            self.raw_base,
            owner,
            repo,
            encode_path(&source.branch),
            encode_path(&skill_path)
        );

        debug!("Fetching SKILL.md from {}", skill_md_url);

        let skill_md_content = self
            .http_client
            .get(&skill_md_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let metadata = parse_skill_frontmatter(&skill_md_content)?;
        let files = skill_files(tree, &skill_path, &skill_md_url)?;

        Ok(SkillListing {
            name: metadata.name.unwrap_or_else(|| skill_dir.to_string()),
            description: metadata.description,
            source_id: tokenize_name(&source.label),
            author: metadata.author,
            version: metadata.version,
            tags: metadata.tags.unwrap_or_default(),
            source_label: source.label.clone(),
            source_repo: source.repo_url.clone(),
            source_path: skill_path,
            source_branch: source.branch.clone(),
            skill_md_url,
            is_multi_file: files.len() > 1 || files.iter().any(|file| file.path.contains('/')),
            files,
        })
    }

    /// List every file below `folder` of a repository's branch, by its path
    /// from the root of the repository.
    ///
    /// Fails rather than returning a list that may lack files: GitHub allows
    /// 60 requests an hour without a login, and cuts very large lists short.
    async fn fetch_tree(
        &self,
        repo_url: &str,
        branch: &str,
        folder: &str,
    ) -> Result<RepositoryTree, MarketplaceError> {
        let (owner, repo) = parse_github_url(repo_url)?;
        let repo = format!("{owner}/{repo}");
        let tree = self.request_tree(&repo, branch, true).await?;
        if !tree.truncated {
            return Ok(tree);
        }

        // The list of the folder alone may still be short enough.
        let too_many = || {
            MarketplaceError::SkillSourceError(format!(
                "{repo} has too many files for GitHub to list them all"
            ))
        };
        let folders: Vec<&str> = folder.split('/').filter(|name| !name.is_empty()).collect();
        let mut sha = branch.to_string();
        for name in &folders {
            let level = self.request_tree(&repo, &sha, false).await?;
            let entry = level
                .tree
                .into_iter()
                .find(|entry| entry.entry_type == "tree" && entry.path == *name);
            sha = match entry {
                Some(entry) => entry.sha,
                None if level.truncated => return Err(too_many()),
                None => {
                    return Err(MarketplaceError::SkillSourceError(format!(
                        "{repo_url} has no folder '{folder}'"
                    )))
                }
            };
        }
        if folders.is_empty() {
            return Err(too_many());
        }
        let mut tree = self.request_tree(&repo, &sha, true).await?;
        if tree.truncated {
            return Err(too_many());
        }
        let parent = folders.join("/");
        for entry in &mut tree.tree {
            entry.path = format!("{parent}/{}", entry.path);
        }
        Ok(tree)
    }

    /// Ask GitHub for a git tree by branch or hash, optionally with everything
    /// below it.
    async fn request_tree(
        &self,
        repo: &str,
        tree: &str,
        recursive: bool,
    ) -> Result<RepositoryTree, MarketplaceError> {
        let url = format!(
            "{}/repos/{repo}/git/trees/{}{}",
            self.api_base,
            urlencoding::encode(tree),
            if recursive { "?recursive=1" } else { "" }
        );
        debug!("Listing files: {}", url);

        let response = self
            .http_client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        let status = response.status();
        if matches!(status.as_u16(), 403 | 429) {
            return Err(MarketplaceError::SkillSourceError(format!(
                "GitHub refused to list the files of {repo} ({status}). Its limit of \
                 requests per hour is probably used up; try again later"
            )));
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(MarketplaceError::SkillSourceError(format!(
                "GitHub API returned {}: {}",
                status, body
            )));
        }
        Ok(response.json().await?)
    }

    /// Download a skill's files to a directory
    ///
    /// The files are listed anew, so the skill arrives with all it has now,
    /// whatever `listing.files` said when it was cached.
    ///
    /// On failure the directory holds whatever was written so far; callers
    /// pass a staging directory and discard it (see `crate::staging`).
    pub async fn download_skill(
        &self,
        listing: &SkillListing,
        target_dir: &Path,
    ) -> Result<(), MarketplaceError> {
        let tree = self
            .fetch_tree(
                &listing.source_repo,
                &listing.source_branch,
                &listing.source_path,
            )
            .await?;
        let files = skill_files(&tree, &listing.source_path, &listing.skill_md_url)?;
        self.download_files(&listing.skill_md_url, &files, target_dir)
            .await?;
        info!("Downloaded skill '{}' to {:?}", listing.name, target_dir);
        Ok(())
    }

    /// Download `SKILL.md` and `files` to a directory
    async fn download_files(
        &self,
        skill_md_url: &str,
        files: &[SkillFileInfo],
        target_dir: &Path,
    ) -> Result<(), MarketplaceError> {
        // Reject the entire manifest before any filesystem or network side effects.
        if files.len() > MAX_SKILL_FILES {
            return Err(MarketplaceError::InstallError(format!(
                "The skill lists {} files; the limit is {MAX_SKILL_FILES}",
                files.len()
            )));
        }
        // Compared without regard to letter case, so the skill installs to the
        // same tree on case-sensitive and case-insensitive filesystems.
        let mut seen = std::collections::HashSet::new();
        for file in files {
            validate_skill_file_path(&file.path)?;
            if !seen.insert(file.path.to_lowercase()) {
                return Err(MarketplaceError::InstallError(format!(
                    "The skill lists '{}' more than once (names differing only by letter \
                     case count as the same file)",
                    file.path
                )));
            }
            let relative_path = Path::new(&file.path);
            if relative_path.components().count() == 1
                && relative_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
            {
                return Err(MarketplaceError::InstallError(
                    "Additional skill files cannot replace SKILL.md".to_string(),
                ));
            }
        }
        std::fs::create_dir_all(target_dir).map_err(|e| {
            MarketplaceError::InstallError(format!("Failed to create directory: {}", e))
        })?;

        let mut remaining_bytes = MAX_SKILL_DOWNLOAD_BYTES;
        let skill_md_path = prepare_skill_file_path(target_dir, "SKILL.md")?;
        let skill_md = self
            .download_file(skill_md_url, &mut remaining_bytes)
            .await?;

        std::fs::write(skill_md_path, skill_md).map_err(|e| {
            MarketplaceError::InstallError(format!("Failed to write SKILL.md: {}", e))
        })?;

        // Download additional files
        for file in files {
            let file_path = prepare_skill_file_path(target_dir, &file.path)?;
            let content = self.download_file(&file.url, &mut remaining_bytes).await?;

            std::fs::write(&file_path, content).map_err(|e| {
                MarketplaceError::InstallError(format!("Failed to write {}: {}", file.path, e))
            })?;
        }

        Ok(())
    }

    /// The start of one file of a skill, named by its path in the listing:
    /// the listing alone decides which addresses are fetched.
    pub async fn preview_file(
        &self,
        listing: &SkillListing,
        path: &str,
    ) -> Result<SkillFilePreview, MarketplaceError> {
        let url = if path == "SKILL.md" {
            &listing.skill_md_url
        } else {
            &listing
                .files
                .iter()
                .find(|file| file.path == path)
                .ok_or_else(|| {
                    MarketplaceError::SkillSourceError(format!(
                        "The skill '{}' has no file '{path}'",
                        listing.name
                    ))
                })?
                .url
        };
        let mut response = self.http_client.get(url).send().await?.error_for_status()?;
        let mut bytes = Vec::new();
        while bytes.len() <= MAX_SKILL_PREVIEW_BYTES {
            let Some(chunk) = response.chunk().await? else {
                break;
            };
            bytes.extend_from_slice(&chunk);
        }
        let truncated = bytes.len() > MAX_SKILL_PREVIEW_BYTES;
        bytes.truncate(MAX_SKILL_PREVIEW_BYTES);
        if bytes.contains(&0) {
            return Err(MarketplaceError::SkillSourceError(format!(
                "'{path}' is not a text file"
            )));
        }
        Ok(SkillFilePreview {
            content: String::from_utf8_lossy(&bytes).into_owned(),
            truncated,
        })
    }

    async fn download_file(
        &self,
        url: &str,
        remaining_bytes: &mut usize,
    ) -> Result<Vec<u8>, MarketplaceError> {
        let mut response = self.http_client.get(url).send().await?.error_for_status()?;
        let limit = MAX_SKILL_FILE_BYTES.min(*remaining_bytes);
        // Name the limit that is actually binding for this file.
        let too_large = || {
            MarketplaceError::InstallError(if *remaining_bytes < MAX_SKILL_FILE_BYTES {
                format!(
                    "The skill is larger than the {} MiB limit for one install",
                    MAX_SKILL_DOWNLOAD_BYTES / (1024 * 1024)
                )
            } else {
                format!(
                    "A skill file is larger than the {} MiB limit for one file: {url}",
                    MAX_SKILL_FILE_BYTES / (1024 * 1024)
                )
            })
        };
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(too_large());
        }
        let mut content = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > limit.saturating_sub(content.len()) {
                return Err(too_large());
            }
            content.extend_from_slice(&chunk);
        }
        *remaining_bytes -= content.len();
        Ok(content)
    }
}

pub(crate) fn validate_skill_file_path(relative: &str) -> Result<(), MarketplaceError> {
    if relative.is_empty()
        || relative.contains(['\\', ':', '\0'])
        || Path::new(relative)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(MarketplaceError::InstallError(format!(
            "Invalid skill file path: {relative}"
        )));
    }
    if let Some(reason) = relative
        .split('/')
        .find_map(lr_utils::fs::non_portable_component)
    {
        return Err(MarketplaceError::InstallError(format!(
            "Invalid skill file path ({reason}): {relative}"
        )));
    }
    let shown = || relative.chars().take(80).collect::<String>();
    if relative.len() > MAX_SKILL_PATH_BYTES {
        return Err(MarketplaceError::InstallError(format!(
            "Skill file path is longer than the {MAX_SKILL_PATH_BYTES}-byte limit: {}...",
            shown()
        )));
    }
    if relative
        .split('/')
        .any(|component| component.len() > MAX_SKILL_COMPONENT_BYTES)
    {
        return Err(MarketplaceError::InstallError(format!(
            "Skill file name is longer than the {MAX_SKILL_COMPONENT_BYTES}-byte limit: {}...",
            shown()
        )));
    }
    if Path::new(relative).components().count() > MAX_SKILL_PATH_DEPTH {
        return Err(MarketplaceError::InstallError(format!(
            "Skill file path is nested deeper than the limit of {MAX_SKILL_PATH_DEPTH} \
             folders: {}...",
            shown()
        )));
    }
    Ok(())
}

/// Reject existing symlinks before creating directories or overwriting a file.
pub(crate) fn prepare_skill_file_path(
    target_dir: &Path,
    relative: &str,
) -> Result<PathBuf, MarketplaceError> {
    validate_skill_file_path(relative)?;
    let mut destination = target_dir.to_path_buf();
    let mut components = Path::new(relative).components().peekable();
    while let Some(component) = components.next() {
        destination.push(component);
        match std::fs::symlink_metadata(&destination) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(MarketplaceError::InstallError(format!(
                    "Skill file path contains a symlink: {relative}"
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if components.peek().is_some() {
                    std::fs::create_dir(&destination).map_err(|e| {
                        MarketplaceError::InstallError(format!(
                            "Failed to create skill directory: {e}"
                        ))
                    })?;
                }
            }
            Err(error) => {
                return Err(MarketplaceError::InstallError(format!(
                    "Failed to inspect skill file path: {error}"
                )))
            }
        }
    }
    Ok(destination)
}

impl Clone for SkillSourcesClient {
    fn clone(&self) -> Self {
        Self {
            http_client: self.http_client.clone(),
            api_base: self.api_base.clone(),
            raw_base: self.raw_base.clone(),
            sources: self.sources.clone(),
            memory_cache: self.memory_cache.clone(),
        }
    }
}

impl Default for SkillSourcesClient {
    fn default() -> Self {
        Self::new(vec![])
    }
}

/// The skills of one source
struct FetchedSkills {
    skills: Vec<SkillListing>,
    /// Whether every skill of the source could be read. Only then is the
    /// result worth keeping.
    complete: bool,
}

/// GitHub git trees API response
#[derive(Debug, Deserialize)]
struct RepositoryTree {
    tree: Vec<TreeEntry>,
    /// GitHub left out entries
    #[serde(default)]
    truncated: bool,
}

#[derive(Debug, Deserialize)]
struct TreeEntry {
    /// Path from the listed tree
    path: String,
    sha: String,
    mode: String,
    #[serde(rename = "type")]
    entry_type: String,
}

/// Git's file mode of a symbolic link
const SYMLINK_MODE: &str = "120000";

impl RepositoryTree {
    /// The files anywhere below a folder, by their path within it. Symbolic
    /// links are left out: their content is only the name of another file.
    fn files_below<'a>(&'a self, folder: &'a str) -> impl Iterator<Item = &'a str> {
        self.tree
            .iter()
            .filter(|entry| entry.entry_type == "blob" && entry.mode != SYMLINK_MODE)
            .filter_map(move |entry| {
                if folder.is_empty() {
                    return Some(entry.path.as_str());
                }
                entry.path.strip_prefix(folder)?.strip_prefix('/')
            })
    }
}

/// The files of a skill besides `SKILL.md`. They lie next to it, so their URLs
/// follow from its URL.
fn skill_files(
    tree: &RepositoryTree,
    skill_path: &str,
    skill_md_url: &str,
) -> Result<Vec<SkillFileInfo>, MarketplaceError> {
    let gone = || {
        MarketplaceError::SkillSourceError(format!(
            "The repository has no skill at '{skill_path}' any more"
        ))
    };
    let base = skill_md_url.strip_suffix("SKILL.md").ok_or_else(gone)?;
    let (manifest, files): (Vec<_>, Vec<_>) = tree
        .files_below(skill_path.trim_matches('/'))
        .partition(|path| *path == "SKILL.md");
    if manifest.is_empty() {
        return Err(gone());
    }
    Ok(files
        .into_iter()
        .map(|path| SkillFileInfo {
            path: path.to_string(),
            url: format!("{base}{}", encode_path(path)),
        })
        .collect())
}

/// Percent-encode the segments of a path, keeping its slashes.
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(urlencoding::encode)
        .collect::<Vec<_>>()
        .join("/")
}

/// Parsed SKILL.md frontmatter
#[derive(Debug, Default)]
struct SkillMetadata {
    name: Option<String>,
    description: Option<String>,
    author: Option<String>,
    version: Option<String>,
    tags: Option<Vec<String>>,
}

/// Parse a GitHub repo URL to extract owner and repo
fn parse_github_url(url: &str) -> Result<(String, String), MarketplaceError> {
    // Handle various GitHub URL formats:
    // - https://github.com/owner/repo
    // - https://github.com/owner/repo.git
    // - github.com/owner/repo

    let url = url.trim_end_matches('/').trim_end_matches(".git");

    let parts: Vec<&str> = url.split('/').collect();

    // Find "github.com" in the path and extract owner/repo after it
    let github_idx = parts.iter().position(|&p| p == "github.com");

    match github_idx {
        Some(idx) if parts.len() > idx + 2 => {
            Ok((parts[idx + 1].to_string(), parts[idx + 2].to_string()))
        }
        _ => Err(MarketplaceError::ParseError(format!(
            "Invalid GitHub URL: {}",
            url
        ))),
    }
}

/// Parse SKILL.md frontmatter (YAML between --- markers)
fn parse_skill_frontmatter(content: &str) -> Result<SkillMetadata, MarketplaceError> {
    let lines: Vec<&str> = content.lines().collect();

    // Find frontmatter boundaries
    if lines.first() != Some(&"---") {
        return Err(MarketplaceError::ParseError(
            "SKILL.md must start with ---".to_string(),
        ));
    }

    let end_idx = lines
        .iter()
        .skip(1)
        .position(|&l| l == "---")
        .ok_or_else(|| {
            MarketplaceError::ParseError("SKILL.md frontmatter not closed".to_string())
        })?;

    let frontmatter = lines[1..=end_idx].join("\n");

    // Parse YAML
    let yaml: serde_yaml::Value = serde_yaml::from_str(&frontmatter)
        .map_err(|e| MarketplaceError::ParseError(format!("Invalid YAML frontmatter: {}", e)))?;

    Ok(SkillMetadata {
        name: yaml.get("name").and_then(|v| v.as_str()).map(String::from),
        description: yaml
            .get("description")
            .and_then(|v| v.as_str())
            .map(String::from),
        author: yaml
            .get("author")
            .and_then(|v| v.as_str())
            .map(String::from),
        version: yaml
            .get("version")
            .and_then(|v| v.as_str())
            .map(String::from),
        tags: yaml.get("tags").and_then(|v| {
            v.as_sequence().map(|seq| {
                seq.iter()
                    .filter_map(|t| t.as_str().map(String::from))
                    .collect()
            })
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn invalid_manifest_is_rejected_before_io() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("not-created");
        let client = SkillSourcesClient::default();
        for path in [
            "SKILL.md",
            "skill.md",
            "SKILL.md/",
            "SKILL.md/.",
            "../outside",
            "/outside",
        ] {
            let files = [SkillFileInfo {
                path: path.to_string(),
                url: "not-a-valid-url".to_string(),
            }];
            let error = client
                .download_files("not-a-valid-url", &files, &target)
                .await
                .unwrap_err();
            assert!(
                matches!(error, MarketplaceError::InstallError(_)),
                "unexpected error for {path}: {error}"
            );
            assert!(!target.exists(), "invalid manifest created a directory");
        }
    }

    #[tokio::test]
    async fn manifest_budgets_are_checked_before_io() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("not-created");
        let client = SkillSourcesClient::default();
        let files = |paths: Vec<String>| -> Vec<SkillFileInfo> {
            paths
                .into_iter()
                .map(|path| SkillFileInfo {
                    path,
                    url: "not-a-valid-url".to_string(),
                })
                .collect()
        };
        let cases = [
            (
                (0..=MAX_SKILL_FILES).map(|i| format!("f{i}")).collect(),
                "The skill lists 1001 files; the limit is 1000",
            ),
            (
                vec!["Readme.md".to_string(), "README.md".to_string()],
                "more than once",
            ),
            (vec!["a/b".to_string(), "a/b".to_string()], "more than once"),
            (
                vec![vec!["d"; MAX_SKILL_PATH_DEPTH + 1].join("/")],
                "nested deeper than the limit of 32",
            ),
            (
                vec!["n".repeat(MAX_SKILL_COMPONENT_BYTES + 1)],
                "longer than the 255-byte limit",
            ),
            (
                vec![vec!["n".repeat(200); 6].join("/")],
                "longer than the 1024-byte limit",
            ),
        ];
        for (paths, expected) in cases {
            let error = client
                .download_files("not-a-valid-url", &files(paths), &target)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!target.exists(), "{expected}: created a directory");
        }
    }

    const SKILL_MD: &str = "---\nname: example\ndescription: An example\n---\nBody\n";
    const TREE_PATH: &str = "/repos/owner/repo/git/trees/main";

    async fn answer(server: &MockServer, at: &str, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(response)
            .mount(server)
            .await;
    }

    /// A server that stands for GitHub, with a repository of the given entries
    /// (path, type, mode) below `skills/`.
    async fn github(entries: &[(&str, &str, &str)], truncated: bool) -> MockServer {
        let server = MockServer::start().await;
        let tree: Vec<_> = entries
            .iter()
            .map(|(path, kind, mode)| {
                serde_json::json!({
                    "path": format!("skills/{path}"), "type": kind, "mode": mode, "sha": "0"
                })
            })
            .collect();
        answer(
            &server,
            TREE_PATH,
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"tree": tree, "truncated": truncated})),
        )
        .await;
        server
    }

    fn client_of(server: &MockServer) -> SkillSourcesClient {
        let client = SkillSourcesClient::for_tests(&server.uri());
        client.set_sources(vec![MarketplaceSkillSource {
            repo_url: "https://github.com/owner/repo".to_string(),
            branch: "main".to_string(),
            path: "skills".to_string(),
            label: "Test".to_string(),
        }]);
        client
    }

    const NESTED: &[(&str, &str, &str)] = &[
        ("README.md", "blob", "100644"),
        ("example", "tree", "040000"),
        ("example/SKILL.md", "blob", "100644"),
        ("example/link.md", "blob", "120000"),
        ("example/module", "commit", "160000"),
        ("example/scripts/lib/a b#1.py", "blob", "100755"),
        ("example-two/notes.md", "blob", "100644"),
        ("group/deep/SKILL.md", "blob", "100644"),
    ];

    #[tokio::test]
    async fn a_skill_is_listed_and_installed_with_nested_files() {
        let server = github(NESTED, false).await;
        let raw = "/raw/owner/repo/main/skills/example";
        answer(
            &server,
            &format!("{raw}/SKILL.md"),
            ResponseTemplate::new(200).set_body_string(SKILL_MD),
        )
        .await;
        answer(
            &server,
            &format!("{raw}/scripts/lib/a%20b%231.py"),
            ResponseTemplate::new(200).set_body_string("print()"),
        )
        .await;
        let client = client_of(&server);

        let mut skills = client.search(None, None).await.unwrap();
        assert_eq!(skills.len(), 1, "{skills:?}");
        let mut skill = skills.remove(0);
        assert_eq!(skill.source_path, "skills/example");
        assert!(skill.is_multi_file);
        let listed: Vec<_> = skill.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(listed, ["scripts/lib/a b#1.py"]);

        // A listing without its files, as an earlier search may have left it.
        skill.files.clear();
        let dir = tempfile::tempdir().unwrap();
        client.download_skill(&skill, dir.path()).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("scripts/lib/a b#1.py")).unwrap(),
            "print()"
        );
        assert!(!dir.path().join("link.md").exists());
    }

    #[tokio::test]
    async fn a_source_that_cannot_be_listed_is_an_error_and_not_cached() {
        let refused = MockServer::start().await;
        answer(&refused, TREE_PATH, ResponseTemplate::new(403)).await;
        let truncated = github(NESTED, true).await;
        for (server, expected) in [(&refused, "limit"), (&truncated, "too many files")] {
            let client = client_of(server);
            let cache = RwLock::new(MarketplaceCache::default());
            for error in [
                client.search_with_cache(None, None, &cache, || {}).await,
                client.search_fresh(None, None, &cache, || {}).await,
                client.search(None, None).await,
            ] {
                let error = error.unwrap_err().to_string();
                assert!(error.contains(expected), "{error}");
            }
            assert!(cache.read().skills_cache.is_empty());
        }
    }

    /// GitHub cuts the list of the whole repository short, but not the one of
    /// the folder with the skills.
    #[tokio::test]
    async fn a_folder_of_a_repository_too_large_to_list_is_listed_alone() {
        use wiremock::matchers::{query_param, query_param_is_missing};
        let server = MockServer::start().await;
        let trees = "/repos/owner/repo/git/trees";
        let entry = |path: &str, kind: &str, sha: &str| {
            let mode = if kind == "tree" { "040000" } else { "100644" };
            serde_json::json!({"path": path, "type": kind, "mode": mode, "sha": sha})
        };
        let list = |entries: Vec<serde_json::Value>, truncated: bool| {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"tree": entries, "truncated": truncated}))
        };
        for (tree, recursive, response) in [
            ("main", true, list(vec![entry("a.txt", "blob", "a")], true)),
            (
                "main",
                false,
                list(
                    vec![entry("skills", "blob", "x"), entry("skills", "tree", "s1")],
                    false,
                ),
            ),
            (
                "s1",
                true,
                list(
                    vec![
                        entry("example/SKILL.md", "blob", "b"),
                        entry("example/run.sh", "blob", "c"),
                    ],
                    false,
                ),
            ),
            (
                "s1",
                false,
                list(vec![entry("example", "tree", "e1")], false),
            ),
            (
                "e1",
                true,
                list(
                    vec![entry("SKILL.md", "blob", "b"), entry("run.sh", "blob", "c")],
                    false,
                ),
            ),
        ] {
            let request = Mock::given(method("GET")).and(path(format!("{trees}/{tree}")));
            let request = match recursive {
                true => request.and(query_param("recursive", "1")),
                false => request.and(query_param_is_missing("recursive")),
            };
            request.respond_with(response).mount(&server).await;
        }
        for (file, body) in [("SKILL.md", SKILL_MD), ("run.sh", "run")] {
            answer(
                &server,
                &format!("/raw/owner/repo/main/skills/example/{file}"),
                ResponseTemplate::new(200).set_body_string(body),
            )
            .await;
        }
        let client = client_of(&server);

        let skills = client.search(None, None).await.unwrap();
        assert_eq!(skills.len(), 1, "{skills:?}");
        assert_eq!(skills[0].source_path, "skills/example");
        assert_eq!(skills[0].files[0].path, "run.sh");
        let dir = tempfile::tempdir().unwrap();
        client.download_skill(&skills[0], dir.path()).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("run.sh")).unwrap(),
            "run"
        );

        let missing = client
            .fetch_tree("https://github.com/owner/repo", "main", "other")
            .await;
        assert!(missing.unwrap_err().to_string().contains("no folder"));
    }

    #[tokio::test]
    async fn a_source_with_an_unreadable_skill_is_not_cached() {
        let server = github(
            &[
                ("one/SKILL.md", "blob", "100644"),
                ("two/SKILL.md", "blob", "100644"),
                ("three/SKILL.md", "blob", "100644"),
            ],
            false,
        )
        .await;
        let raw = "/raw/owner/repo/main/skills";
        for (skill, response) in [
            ("one", ResponseTemplate::new(200).set_body_string(SKILL_MD)),
            ("two", ResponseTemplate::new(429)),
            ("three", ResponseTemplate::new(200).set_body_string("text")),
        ] {
            answer(&server, &format!("{raw}/{skill}/SKILL.md"), response).await;
        }
        let client = client_of(&server);
        let cache = RwLock::new(MarketplaceCache::default());
        let skills = client
            .search_with_cache(None, None, &cache, || {})
            .await
            .unwrap();
        assert_eq!(skills.len(), 1);
        assert!(cache.read().skills_cache.is_empty());
    }

    #[tokio::test]
    async fn a_skill_whose_files_cannot_be_listed_is_not_downloaded() {
        let refused = MockServer::start().await;
        answer(&refused, TREE_PATH, ResponseTemplate::new(403)).await;
        let truncated = github(NESTED, true).await;
        let removed = github(&[("other/SKILL.md", "blob", "100644")], false).await;
        for (server, expected) in [
            (&refused, "limit"),
            (&truncated, "too many files"),
            (&removed, "no skill at 'skills/example'"),
        ] {
            let listing: SkillListing = serde_json::from_value(serde_json::json!({
                "name": "example", "source_id": "test", "source_label": "Test",
                "source_repo": "https://github.com/owner/repo",
                "source_path": "skills/example", "source_branch": "main",
                "skill_md_url": format!("{}/SKILL.md", server.uri()), "is_multi_file": false
            }))
            .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("not-created");
            let error = client_of(server)
                .download_skill(&listing, &target)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!target.exists());
        }
    }

    #[tokio::test]
    async fn size_errors_name_the_limit_that_was_hit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0; 4096];
                let _ = socket.read(&mut request).await;
                // No Content-Length: only the received bytes can be counted.
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n0123456789")
                    .await;
            }
        });
        let client = SkillSourcesClient::for_tests("");
        let mut remaining = 4;
        let error = client
            .download_file(&url, &mut remaining)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Install failed: The skill is larger than the 64 MiB limit for one install"
        );
        assert_eq!(remaining, 4);
        let mut remaining = MAX_SKILL_DOWNLOAD_BYTES;
        assert_eq!(
            client.download_file(&url, &mut remaining).await.unwrap(),
            b"0123456789"
        );
        assert_eq!(remaining, MAX_SKILL_DOWNLOAD_BYTES - 10);
    }

    #[tokio::test]
    async fn skill_download_checks_status_and_streamed_size() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/file", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                for response in [
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 3\r\nConnection: close\r\n\r\nerr",
                    "HTTP/1.1 200 OK\r\nContent-Length: 16777217\r\nConnection: close\r\n\r\n",
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                ] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = [0; 4096];
                    assert!(socket.read(&mut request).await.unwrap() > 0);
                    socket.write_all(response.as_bytes()).await.unwrap();
                }
            });
            let client = SkillSourcesClient::for_tests("");
            let mut remaining = MAX_SKILL_DOWNLOAD_BYTES;
            assert!(client.download_file(&url, &mut remaining).await.is_err());
            assert!(client.download_file(&url, &mut remaining).await.is_err());
            remaining = 4;
            assert!(client.download_file(&url, &mut remaining).await.is_err());
            assert_eq!(remaining, 4);
            assert_eq!(client.download_file(&url, &mut remaining).await.unwrap(), b"ok");
            assert_eq!(remaining, 2);
            server.await.unwrap();
        }).await.expect("local download test timed out");
    }

    #[test]
    fn skill_file_paths_are_relative_and_portable() {
        for path in [
            "",
            "../outside",
            "references/../../outside",
            "/tmp/outside",
            "./SKILL.md",
            "C:/outside",
            r"references\..\outside",
            "references/CON",
            "aux.md",
            "scripts/run.sh.",
        ] {
            assert!(validate_skill_file_path(path).is_err(), "accepted {path:?}");
        }
        for path in ["SKILL.md", "references/guide.md", "scripts/build.sh"] {
            assert!(validate_skill_file_path(path).is_ok(), "rejected {path:?}");
        }
    }

    #[test]
    fn skill_file_path_creates_nested_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = prepare_skill_file_path(dir.path(), "references/nested/guide.md").unwrap();
        assert_eq!(path, dir.path().join("references/nested/guide.md"));
        assert!(path.parent().unwrap().is_dir());
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn skill_file_paths_reject_symlinked_directories_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("references")).unwrap();
        assert!(prepare_skill_file_path(dir.path(), "references/nested/guide.md").is_err());
        assert!(!outside.path().join("nested").exists());
        let secret = outside.path().join("secret");
        std::fs::write(&secret, "keep").unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join("SKILL.md")).unwrap();
        assert!(prepare_skill_file_path(dir.path(), "SKILL.md").is_err());
        assert_eq!(std::fs::read_to_string(secret).unwrap(), "keep");
    }

    #[test]
    fn test_parse_github_url() {
        let (owner, repo) = parse_github_url("https://github.com/anthropics/skills").unwrap();
        assert_eq!(owner, "anthropics");
        assert_eq!(repo, "skills");

        let (owner, repo) = parse_github_url("https://github.com/owner/repo.git").unwrap();
        assert_eq!(owner, "owner");
        assert_eq!(repo, "repo");

        let (owner, repo) = parse_github_url("github.com/owner/repo/").unwrap();
        assert_eq!(owner, "owner");
        assert_eq!(repo, "repo");
    }

    #[test]
    fn test_parse_skill_frontmatter() {
        let content = r#"---
name: test-skill
description: A test skill
author: Test Author
version: 1.0.0
tags:
  - test
  - example
---
# Test Skill

This is the body.
"#;

        let metadata = parse_skill_frontmatter(content).unwrap();
        assert_eq!(metadata.name, Some("test-skill".to_string()));
        assert_eq!(metadata.description, Some("A test skill".to_string()));
        assert_eq!(metadata.author, Some("Test Author".to_string()));
        assert_eq!(metadata.version, Some("1.0.0".to_string()));
        assert_eq!(
            metadata.tags,
            Some(vec!["test".to_string(), "example".to_string()])
        );
    }

    #[test]
    fn test_parse_skill_frontmatter_minimal() {
        let content = r#"---
name: minimal
---
Body
"#;

        let metadata = parse_skill_frontmatter(content).unwrap();
        assert_eq!(metadata.name, Some("minimal".to_string()));
        assert_eq!(metadata.description, None);
    }
}
