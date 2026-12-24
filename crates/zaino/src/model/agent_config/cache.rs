//! Content-hash parse cache shared by the Files mode detail pane (`DESIGN.md` §12.6).

use std::collections::HashMap;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::PreviewKind;
use super::frontmatter::{FrontmatterView, parse_frontmatter};
use super::markdown::{MarkdownDoc, parse_markdown, parse_plain_text};

/// Fully parsed file content: ordered frontmatter and safe Markdown blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFile {
    /// Frontmatter card state.
    pub frontmatter: FrontmatterView,
    /// Markdown body, with the frontmatter block removed.
    pub body: String,
    /// Parsed Markdown blocks.
    pub markdown: MarkdownDoc,
}

/// Parses file content into [`ParsedFile`].
///
/// Runs off the UI thread in the Client; pure and synchronous so tests call it directly.
#[must_use]
pub fn parse_file(content: &str) -> ParsedFile {
    let parsed = parse_frontmatter(content);
    let markdown = parse_markdown(&parsed.body);
    ParsedFile {
        frontmatter: parsed.view,
        body: parsed.body,
        markdown,
    }
}

/// Parses file content according to the preview kind chosen from `path`.
///
/// TOML files keep their raw lines and indentation instead of going through the Markdown parser.
#[must_use]
pub fn parse_file_for_path(path: &str, content: &str) -> ParsedFile {
    match PreviewKind::for_path(path) {
        PreviewKind::Markdown => parse_file(content),
        PreviewKind::PlainText => ParsedFile {
            frontmatter: FrontmatterView::default(),
            body: content.to_owned(),
            markdown: parse_plain_text(content),
        },
    }
}

/// Returns the cache key for a Store file, namespaced by preview kind.
#[must_use]
pub fn preview_hash(path: &str, content: &str) -> String {
    match PreviewKind::for_path(path) {
        PreviewKind::Markdown => content_hash(content),
        PreviewKind::PlainText => content_hash(&format!("plain\0{content}")),
    }
}

/// Returns the lowercase SHA-256 hash used as the cache key.
#[must_use]
pub fn content_hash(content: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(content.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Cache of parsed files keyed by content hash, so live reloads skip unchanged files.
#[derive(Debug, Default)]
pub struct ParseCache {
    entries: HashMap<String, Arc<ParsedFile>>,
}

impl ParseCache {
    /// Returns the parsed file for `content`, parsing and caching it on the first request.
    pub fn get_or_parse(&mut self, content: &str) -> Arc<ParsedFile> {
        let key = content_hash(content);
        if let Some(parsed) = self.entries.get(&key) {
            return Arc::clone(parsed);
        }
        let parsed = Arc::new(parse_file(content));
        drop(self.entries.insert(key, Arc::clone(&parsed)));
        parsed
    }

    /// Returns the parsed file for `path` and `content`, parsing and caching it on the first request.
    pub fn get_or_parse_for_path(&mut self, path: &str, content: &str) -> Arc<ParsedFile> {
        let key = preview_hash(path, content);
        if let Some(parsed) = self.entries.get(&key) {
            return Arc::clone(parsed);
        }
        let parsed = Arc::new(parse_file_for_path(path, content));
        drop(self.entries.insert(key, Arc::clone(&parsed)));
        parsed
    }

    /// Returns the cached parse for `hash`, if present.
    #[must_use]
    pub fn get(&self, hash: &str) -> Option<Arc<ParsedFile>> {
        self.entries.get(hash).map(Arc::clone)
    }

    /// Inserts an already-parsed file under `hash` and returns the cached value.
    pub fn insert(&mut self, hash: String, parsed: Arc<ParsedFile>) -> Arc<ParsedFile> {
        if let Some(existing) = self.entries.get(&hash) {
            return Arc::clone(existing);
        }
        drop(self.entries.insert(hash, Arc::clone(&parsed)));
        parsed
    }

    /// Returns the number of cached parsed files.
    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{ParseCache, content_hash, parse_file};

    #[test]
    fn cache_reuses_the_parse_for_identical_content() {
        let mut cache = ParseCache::default();
        let first = cache.get_or_parse("---\nname: x\n---\n# Body\n");
        let second = cache.get_or_parse("---\nname: x\n---\n# Body\n");

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.len(), 1);
        assert_eq!(first.frontmatter.rows[0].key, "name");
    }

    #[test]
    fn cache_parses_changed_content_again() {
        let mut cache = ParseCache::default();
        let first = cache.get_or_parse("one");
        let second = cache.get_or_parse("two");

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn content_hash_is_stable_and_sha256_sized() {
        let hash = content_hash("same content");
        assert_eq!(hash.len(), 64);
        assert_eq!(hash, content_hash("same content"));
        assert_ne!(hash, content_hash("other content"));
    }

    #[test]
    fn parse_file_splits_frontmatter_from_markdown_body() {
        let parsed = parse_file("---\nname: demo\n---\n## Heading\n");
        assert_eq!(parsed.frontmatter.rows[0].key, "name");
        assert_eq!(parsed.markdown.blocks.len(), 1);
    }
}
