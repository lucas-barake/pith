use anyhow::{Context as _, Result};
use util::{
    paths::{PathMatcher, PathStyle},
    rel_path::RelPath,
};

/// Which of the changed files a review shows.
#[derive(Clone, Debug, Default)]
pub struct ReviewFilter {
    include: Vec<Pattern>,
    exclude: Vec<Pattern>,
}

#[derive(Clone, Debug)]
struct Pattern {
    source: String,
    matcher: PathMatcher,
}

impl Pattern {
    fn new(source: &str) -> Result<Self> {
        let glob = source
            .trim()
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string();
        // Like in a gitignore file, a name without a slash matches at any depth
        // and a folder stands for everything in it.
        let globs = match glob.strip_prefix('/') {
            Some(rooted) => [rooted.to_string(), format!("{rooted}/**")],
            None if glob.contains('/') => [glob.clone(), format!("{glob}/**")],
            None => [format!("**/{glob}"), format!("**/{glob}/**")],
        };
        let matcher = PathMatcher::new(&globs, PathStyle::Unix)
            .with_context(|| format!("invalid pattern `{source}`"))?;
        Ok(Self {
            source: source.to_string(),
            matcher,
        })
    }

    fn matches(&self, path: &RelPath) -> bool {
        self.matcher.is_match(path)
    }
}

impl ReviewFilter {
    pub fn new(include: &[String], exclude: &[String]) -> Result<Self> {
        let parse = |patterns: &[String]| {
            patterns
                .iter()
                .map(|pattern| Pattern::new(pattern))
                .collect::<Result<Vec<_>>>()
        };
        Ok(Self {
            include: parse(include)?,
            exclude: parse(exclude)?,
        })
    }

    /// The position of the file in the reading order given by the include
    /// patterns, or `None` when the file is left out.
    pub fn rank(&self, path: &RelPath) -> Option<usize> {
        if self.exclude.iter().any(|pattern| pattern.matches(path)) {
            return None;
        }
        if self.include.is_empty() {
            return Some(0);
        }
        self.include
            .iter()
            .position(|pattern| pattern.matches(path))
    }

    /// The patterns that match none of the files, which usually are typos.
    pub fn unmatched<'a>(&'a self, paths: &[&RelPath]) -> Vec<&'a str> {
        self.include
            .iter()
            .chain(&self.exclude)
            .filter(|pattern| !paths.iter().any(|path| pattern.matches(path)))
            .map(|pattern| pattern.source.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use util::rel_path::rel_path;

    fn rank(include: &[&str], exclude: &[&str], path: &str) -> Option<usize> {
        let strings = |patterns: &[&str]| {
            patterns
                .iter()
                .map(|pattern| pattern.to_string())
                .collect::<Vec<_>>()
        };
        ReviewFilter::new(&strings(include), &strings(exclude))
            .unwrap()
            .rank(rel_path(path))
    }

    #[test]
    fn test_include_and_exclude() {
        let path = "crates/cluster/src/bootstrap/mod.rs";
        assert_eq!(rank(&[], &[], path), Some(0));
        assert_eq!(rank(&["crates/cluster"], &[], path), Some(0));
        assert_eq!(rank(&["./crates/cluster/"], &[], path), Some(0));
        assert_eq!(rank(&["bootstrap"], &[], path), Some(0));
        assert_eq!(rank(&["*.rs"], &[], path), Some(0));
        assert_eq!(rank(&["/bootstrap"], &[], path), None);
        assert_eq!(rank(&["cluster/src"], &[], path), None);
        assert_eq!(rank(&["*.ts"], &[], path), None);
        assert_eq!(rank(&["crates/cluster"], &["bootstrap"], path), None);
        assert_eq!(rank(&[], &["crates/*/src"], path), None);
    }

    #[test]
    fn test_include_order_is_the_reading_order() {
        let include = ["main.ts", "src/bootstrap", "src"];
        assert_eq!(rank(&include, &[], "src/cluster.ts"), Some(2));
        assert_eq!(rank(&include, &[], "src/bootstrap/a.ts"), Some(1));
        assert_eq!(rank(&include, &[], "src/main.ts"), Some(0));
    }

    #[test]
    fn test_unmatched_and_invalid_patterns() {
        let filter = ReviewFilter::new(&["src".into(), "typo".into()], &["*.lock".into()]).unwrap();
        assert_eq!(
            filter.unmatched(&[rel_path("src/a.ts")]),
            vec!["typo", "*.lock"]
        );
        assert!(ReviewFilter::new(&["a[".into()], &[]).is_err());
    }
}
