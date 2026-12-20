//! Workspace code indexing and repo-map rendering for always-on context.
//!
//! This module keeps a lightweight in-memory index of source files and
//! top-level symbols across common languages (Rust, Python, JS/TS, Go).
//! It is intentionally deterministic and bounded for prompt safety.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

mod symbols;

#[cfg(test)]
use symbols::MAX_IDENTIFIER_LEN;
use symbols::{
    contains_identifier, extract_symbols, is_indexable_source_path, language_for_ext,
    looks_like_identifier, symbol_emoji,
};

const DEFAULT_MAX_INDEXED_FILES: usize = 4_000;
const DEFAULT_MAX_FILE_BYTES: usize = 512 * 1024;
const DEFAULT_REFRESH_INTERVAL_SECS: u64 = 20;
const DEFAULT_REPO_MAP_MAX_FILES: usize = 32;
const DEFAULT_REPO_MAP_MAX_SYMBOLS: usize = 160;

/// A single indexed symbol occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: String,
    pub line: usize,
}

/// Reference match result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceHit {
    pub path: PathBuf,
    pub line: usize,
    pub snippet: String,
}

#[derive(Debug, Clone)]
struct IndexedFile {
    language: String,
    symbols: Vec<SymbolInfo>,
    lines: Vec<String>,
    /// The file's stamp when it was read; `None` when unknown, so it is read again.
    stamp: Option<Stamp>,
}

/// A file's size and modification time. A refresh keeps a file whose stamp is unchanged
/// instead of reading it again, so an edit or permission change that keeps both shows only
/// once either changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> Option<Self> {
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

/// Code index configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeIndexConfig {
    pub enabled: bool,
    pub max_indexed_files: usize,
    pub max_file_bytes: usize,
    pub refresh_interval: Duration,
    pub repo_map_max_files: usize,
    pub repo_map_max_symbols: usize,
}

impl Default for CodeIndexConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_indexed_files: DEFAULT_MAX_INDEXED_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            refresh_interval: Duration::from_secs(DEFAULT_REFRESH_INTERVAL_SECS),
            repo_map_max_files: DEFAULT_REPO_MAP_MAX_FILES,
            repo_map_max_symbols: DEFAULT_REPO_MAP_MAX_SYMBOLS,
        }
    }
}

impl CodeIndexConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(raw) = std::env::var("HERMES_CODE_INDEX_ENABLED") {
            let off = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            );
            cfg.enabled = !off;
        }
        if let Some(v) = env_usize("HERMES_CODE_INDEX_MAX_FILES") {
            cfg.max_indexed_files = v.max(1);
        }
        if let Some(v) = env_usize("HERMES_CODE_INDEX_MAX_FILE_BYTES") {
            cfg.max_file_bytes = v.max(4 * 1024);
        }
        if let Some(v) = env_u64("HERMES_CODE_INDEX_REFRESH_SECS") {
            cfg.refresh_interval = Duration::from_secs(v.max(1));
        }
        if let Some(v) = env_usize("HERMES_REPO_MAP_MAX_FILES") {
            cfg.repo_map_max_files = v.max(1);
        }
        if let Some(v) = env_usize("HERMES_REPO_MAP_MAX_SYMBOLS") {
            cfg.repo_map_max_symbols = v.max(8);
        }
        cfg
    }
}

fn env_usize(key: &str) -> Option<usize> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// Summary stats from a refresh pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexStats {
    pub files_scanned: usize,
    pub files_indexed: usize,
    pub symbols_indexed: usize,
    /// Files read in this pass: new or changed since the last. The rest were kept.
    pub files_read: usize,
}

/// In-memory workspace index.
#[derive(Debug, Clone)]
pub struct CodeIndex {
    workspace_root: PathBuf,
    config: CodeIndexConfig,
    files: HashMap<PathBuf, IndexedFile>,
    last_refresh: Option<Instant>,
    last_stats: IndexStats,
}

impl CodeIndex {
    pub fn new(workspace_root: impl Into<PathBuf>, config: CodeIndexConfig) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            config,
            files: HashMap::new(),
            last_refresh: None,
            last_stats: IndexStats::default(),
        }
    }

    pub fn default_for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        Self::new(workspace_root, CodeIndexConfig::from_env())
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// What the last full refresh did.
    pub fn last_stats(&self) -> &IndexStats {
        &self.last_stats
    }

    /// Whether `other` indexes the same folder with the same settings, so either can stand in
    /// for the other.
    pub(crate) fn same_scope(&self, other: &Self) -> bool {
        self.workspace_root == other.workspace_root && self.config == other.config
    }

    /// Makes the next [`Self::ensure_fresh`] refresh, however recent the last refresh.
    pub(crate) fn expire(&mut self) {
        self.last_refresh = None;
    }

    pub fn ensure_fresh(&mut self) -> IndexStats {
        if !self.config.enabled {
            return IndexStats::default();
        }
        let needs_refresh = self
            .last_refresh
            .map(|last| last.elapsed() >= self.config.refresh_interval)
            .unwrap_or(true);
        if needs_refresh {
            return self.refresh_full();
        }
        IndexStats::default()
    }

    pub fn refresh_full(&mut self) -> IndexStats {
        if !self.config.enabled {
            return IndexStats::default();
        }
        let mut stats = IndexStats::default();
        let Ok(canonical_root) = fs::canonicalize(&self.workspace_root) else {
            self.files.clear();
            self.last_refresh = Some(Instant::now());
            self.last_stats = stats.clone();
            return stats;
        };
        let candidates = collect_source_files(&self.workspace_root, self.config.max_indexed_files);
        stats.files_scanned = candidates.len();

        let mut previous = std::mem::take(&mut self.files);
        let mut next_files = HashMap::new();
        for (path, stamp) in candidates {
            let abs = absolutize(&self.workspace_root, &path);
            let kept = previous
                .remove(&abs)
                .filter(|file| stamp.is_some() && file.stamp == stamp);
            let indexed = match kept {
                Some(file) => file,
                None => {
                    stats.files_read += 1;
                    let Some(file) = index_file(&abs, &canonical_root, self.config.max_file_bytes)
                    else {
                        continue;
                    };
                    // The listing's stamp, taken before the read: a change after it shows as
                    // a new stamp in the next listing, so the file is read again.
                    with_listing_stamp(file, stamp)
                }
            };
            stats.files_indexed += 1;
            stats.symbols_indexed += indexed.symbols.len();
            next_files.insert(abs, indexed);
        }

        self.files = next_files;
        self.last_refresh = Some(Instant::now());
        self.last_stats = stats.clone();
        stats
    }

    pub fn refresh_paths<I>(&mut self, paths: I)
    where
        I: IntoIterator<Item = PathBuf>,
    {
        if !self.config.enabled {
            return;
        }
        let Ok(canonical_root) = fs::canonicalize(&self.workspace_root) else {
            return;
        };
        for path in paths {
            let abs = absolutize(&self.workspace_root, &path);
            if !is_indexable_source_path(&abs) {
                continue;
            }
            if let Some(indexed) = index_file(&abs, &canonical_root, self.config.max_file_bytes) {
                self.files.insert(abs, indexed);
            } else {
                self.files.remove(&abs);
            }
        }
        self.last_refresh = Some(Instant::now());
    }

    pub fn list_file_symbols(&self, file_path: &Path, limit: usize) -> Vec<SymbolInfo> {
        let abs = absolutize(&self.workspace_root, file_path);
        self.files
            .get(&abs)
            .map(|f| f.symbols.iter().take(limit).cloned().collect())
            .unwrap_or_default()
    }

    pub fn find_references(&self, symbol: &str, limit: usize) -> Vec<ReferenceHit> {
        let sym = symbol.trim();
        if !looks_like_identifier(sym) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut paths: Vec<&PathBuf> = self.files.keys().collect();
        paths.sort();
        for path in paths {
            let file = &self.files[path];
            for (idx, line) in file.lines.iter().enumerate() {
                if contains_identifier(line, sym) {
                    out.push(ReferenceHit {
                        path: path.clone(),
                        line: idx + 1,
                        snippet: truncate(line.trim(), 180),
                    });
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
        out
    }

    pub fn render_repo_map(
        &mut self,
        max_files: Option<usize>,
        max_symbols: Option<usize>,
    ) -> String {
        if !self.config.enabled {
            return String::new();
        }
        let _ = self.ensure_fresh();

        let file_limit = max_files.unwrap_or(self.config.repo_map_max_files).max(1);
        let symbol_limit = max_symbols
            .unwrap_or(self.config.repo_map_max_symbols)
            .max(8);
        let mut symbol_budget_left = symbol_limit;
        let mut rows = BTreeMap::<String, Vec<SymbolInfo>>::new();

        let mut paths: Vec<PathBuf> = self.files.keys().cloned().collect();
        paths.sort();
        for abs in paths.into_iter().take(file_limit) {
            let rel = abs
                .strip_prefix(&self.workspace_root)
                .unwrap_or(&abs)
                .to_string_lossy()
                .to_string();
            let file = &self.files[&abs];
            if symbol_budget_left == 0 {
                break;
            }
            let take = file.symbols.len().min(symbol_budget_left).min(14);
            symbol_budget_left = symbol_budget_left.saturating_sub(take);
            let symbols = file.symbols.iter().take(take).cloned().collect::<Vec<_>>();
            rows.insert(format!("{rel} ({})", file.language), symbols);
        }

        if rows.is_empty() {
            return String::new();
        }

        let mut out = String::from("## Repository Map (always-on code index)\n");
        for (file, symbols) in rows {
            out.push_str(&format!("- {file}\n"));
            if symbols.is_empty() {
                continue;
            }
            for sym in symbols {
                out.push_str(&format!(
                    "  - {} {} (line {})\n",
                    symbol_emoji(&sym.kind),
                    sym.name,
                    sym.line
                ));
            }
        }
        truncate(&out, 7_500)
    }
}

/// Up to `max_files` source files under `root`, each with its stamp from the directory listing
/// (on Windows, without a further system call).
fn collect_source_files(root: &Path, max_files: usize) -> Vec<(PathBuf, Option<Stamp>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(ft) = entry.file_type() {
                let path = entry.path();
                if ft.is_dir() {
                    if should_skip_dir(&path) {
                        continue;
                    }
                    stack.push(path);
                } else if ft.is_file() && is_indexable_source_path(&path) {
                    let stamp = entry.metadata().ok().as_ref().and_then(Stamp::of);
                    out.push((path, stamp));
                    if out.len() >= max_files {
                        return out;
                    }
                }
            }
        }
    }
    out
}

fn should_skip_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git"
            | "target"
            | "node_modules"
            | ".venv"
            | "venv"
            | ".next"
            | ".cache"
            | "dist"
            | "build"
            | "__pycache__"
    )
}

fn with_listing_stamp(mut file: IndexedFile, stamp: Option<Stamp>) -> IndexedFile {
    file.stamp = stamp;
    file
}

fn open_regular_file_no_follow(path: &Path) -> Option<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    opts.open(path).ok()
}

fn read_bounded_utf8<R: std::io::Read>(reader: R, max_file_bytes: usize) -> Option<String> {
    use std::io::Read as _;

    let limit = (max_file_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    reader.take(limit).read_to_end(&mut buf).ok()?;
    if buf.len() > max_file_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn resolve_confined_regular_path(path: &Path, canonical_root: &Path) -> Option<PathBuf> {
    let link_meta = fs::symlink_metadata(path).ok()?;
    if !link_meta.file_type().is_file() {
        return None;
    }
    let canonical_path = fs::canonicalize(path).ok()?;
    canonical_path
        .starts_with(canonical_root)
        .then_some(canonical_path)
}

fn index_file(path: &Path, canonical_root: &Path, max_file_bytes: usize) -> Option<IndexedFile> {
    let canonical_path = resolve_confined_regular_path(path, canonical_root)?;
    let file = open_regular_file_no_follow(&canonical_path)?;
    let meta = file.metadata().ok()?;
    let content = read_bounded_utf8(file, max_file_bytes)?;
    let language = language_for_ext(path).to_string();
    let symbols = extract_symbols(path, &content);
    let lines = content.lines().map(str::to_string).collect::<Vec<_>>();
    Some(IndexedFile {
        language,
        symbols,
        lines,
        stamp: Stamp::of(&meta),
    })
}

fn truncate(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let mut out = input.chars().take(max_chars).collect::<String>();
    out.push_str("...");
    out
}

fn absolutize(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_tests;
