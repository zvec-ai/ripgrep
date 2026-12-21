//! Embed ripgrep's Rust regex and file selection rules without parsing
//! process arguments, reading configuration or installing global handlers.
//! A caller can use the same matcher and searcher for a file, reader or
//! byte slice, with its own grep sink for structured results.

pub use {grep, ignore};

/// Indicates what kind of boundary mode to use (line or word).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundaryMode {
    /// Only allow matches when surrounded by line boundaries.
    Line,
    /// Only allow matches when surrounded by word boundaries.
    Word,
}

/// Indicates the case mode for how to interpret all patterns given to ripgrep.
///
/// The default is `Sensitive`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CaseMode {
    /// Patterns are matched case sensitively. i.e., `a` does not match `A`.
    #[default]
    Sensitive,
    /// Patterns are matched case insensitively. i.e., `a` does match `A`.
    Insensitive,
    /// Patterns are automatically matched case insensitively only when they
    /// consist of all lowercase literal characters. For example, the pattern
    /// `a` will match `A` but `A` will not match `a`.
    Smart,
}

/// Matching options shared by the command line and embedded searches.
#[derive(Clone, Debug, Default)]
pub struct SearchConfig {
    /// Case sensitivity of the patterns.
    pub case: CaseMode,
    /// Restrict matches to words or whole lines.
    pub boundary: Option<BoundaryMode>,
    /// Interpret patterns literally.
    pub fixed_strings: bool,
    /// Permit matches across line boundaries.
    pub multiline: bool,
    /// Let a dot match newlines in multiline mode.
    pub multiline_dotall: bool,
    /// Line ending shared by matcher and searcher. Defaults to LF.
    pub line_terminator: grep::matcher::LineTerminator,
    /// Disable Unicode in the regex engine.
    pub no_unicode: bool,
    /// Reject patterns that require a NUL byte.
    pub ban_nul: bool,
    /// Compiled regex size limit in bytes.
    pub regex_size_limit: Option<usize>,
    /// Lazy DFA cache limit in bytes.
    pub dfa_size_limit: Option<usize>,
    /// Select lines that do not match.
    pub invert_match: bool,
    /// Stop at the first non-match following a match.
    pub stop_on_nonmatch: bool,
}

impl SearchConfig {
    /// Compile a set of patterns as a single alternation.
    pub fn matcher<P: AsRef<str>>(
        &self,
        patterns: &[P],
    ) -> Result<grep::regex::RegexMatcher, grep::regex::Error> {
        let mut builder = grep::regex::RegexMatcherBuilder::new();
        builder
            .multi_line(true)
            .unicode(!self.no_unicode)
            .octal(false)
            .fixed_strings(self.fixed_strings);
        match self.case {
            CaseMode::Sensitive => builder.case_insensitive(false),
            CaseMode::Insensitive => builder.case_insensitive(true),
            CaseMode::Smart => builder.case_smart(true),
        };
        if let Some(ref boundary) = self.boundary {
            match *boundary {
                BoundaryMode::Line => builder.whole_line(true),
                BoundaryMode::Word => builder.word(true),
            };
        }
        // Set CRLF anchoring before clearing the terminator for cross-line
        // matches. A multiline pattern may consume the terminator itself.
        if self.line_terminator.is_crlf() {
            builder.crlf(true);
        }
        if self.multiline {
            builder
                .line_terminator(None)
                .dot_matches_new_line(self.multiline_dotall);
        } else if !self.line_terminator.is_crlf() {
            builder.line_terminator(Some(self.line_terminator.as_byte()));
        }
        if let Some(limit) = self.regex_size_limit {
            builder.size_limit(limit);
        }
        if let Some(limit) = self.dfa_size_limit {
            builder.dfa_size_limit(limit);
        }
        if self.ban_nul {
            builder.ban_byte(Some(b'\x00'));
        }
        builder.build_many(patterns)
    }

    /// Create a matching searcher configuration. The host chooses encoding,
    /// binary detection, limits and output according to the source and sink.
    pub fn searcher_builder(&self) -> grep::searcher::SearcherBuilder {
        let mut builder = grep::searcher::SearcherBuilder::new();
        builder
            .line_terminator(self.line_terminator)
            .invert_match(self.invert_match)
            .multi_line(self.multiline)
            .stop_on_nonmatch(self.stop_on_nonmatch);
        builder
    }
}

/// Traversal options shared by the command line and embedded searches.
#[derive(Clone, Debug, Default)]
pub struct WalkConfig {
    /// Maximum depth below each input path.
    pub max_depth: Option<usize>,
    /// Skip files exceeding this size in bytes.
    pub max_filesize: Option<u64>,
    /// Follow symbolic links while traversing directories.
    pub follow: bool,
    /// Stay on the file system of each root.
    pub one_file_system: bool,
    /// Include hidden entries.
    pub hidden: bool,
    /// Do not load ignore files from parent directories.
    pub no_ignore_parent: bool,
    /// Disable .ignore and .rgignore.
    pub no_ignore_dot: bool,
    /// Disable version control ignore rules.
    pub no_ignore_vcs: bool,
    /// Disable global Git ignore rules.
    pub no_ignore_global: bool,
    /// Disable Git repository excludes.
    pub no_ignore_exclude: bool,
    /// Apply Git ignore rules outside repositories.
    pub no_require_git: bool,
    /// Match ignore file patterns case insensitively.
    pub ignore_file_case_insensitive: bool,
}

impl WalkConfig {
    /// Apply ripgrep's discovery rules once to a walker. The caller provides
    /// roots, working directory, globs, file types and any custom filters.
    pub fn configure(&self, builder: &mut ignore::WalkBuilder) {
        builder
            .max_depth(self.max_depth)
            .follow_links(self.follow)
            .max_filesize(self.max_filesize)
            .same_file_system(self.one_file_system)
            .hidden(!self.hidden)
            .parents(!self.no_ignore_parent)
            .ignore(!self.no_ignore_dot)
            .git_global(!self.no_ignore_vcs && !self.no_ignore_global)
            .git_ignore(!self.no_ignore_vcs)
            .git_exclude(!self.no_ignore_vcs && !self.no_ignore_exclude)
            .require_git(!self.no_require_git)
            .ignore_case_insensitive(self.ignore_file_case_insensitive);
        if !self.no_ignore_dot {
            builder.add_custom_ignore_filename(".rgignore");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grep::searcher::sinks::UTF8;

    #[test]
    fn crlf_anchors_allow_cross_line_matches_only_in_multiline_mode() {
        let mut config = SearchConfig {
            line_terminator: grep::matcher::LineTerminator::crlf(),
            ..SearchConfig::default()
        };
        let patterns = [r"^one\r\ntwo$"];
        assert!(config.matcher(&patterns).is_err());
        config.multiline = true;
        let matcher = config.matcher(&patterns).unwrap();
        let mut lines = vec![];
        config
            .searcher_builder()
            .line_number(true)
            .build()
            .search_slice(
                &matcher,
                b"one\r\ntwo\r\n",
                UTF8(|n, _| {
                    lines.push(n);
                    Ok(true)
                }),
            )
            .unwrap();
        assert_eq!(lines, [1]);
    }

    #[test]
    fn reader_and_slice_share_matcher_semantics() {
        let config = SearchConfig {
            case: CaseMode::Smart,
            boundary: Some(BoundaryMode::Line),
            line_terminator: grep::matcher::LineTerminator::crlf(),
            fixed_strings: true,
            ..SearchConfig::default()
        };
        let matcher = config.matcher(&["a.b", "xyz"]).unwrap();
        let mut searcher = config.searcher_builder().line_number(true).build();
        let bytes = b"A.B\r\naxb\r\nzxyz\r\nXYZ\r\n";
        let mut hits = vec![];
        searcher
            .search_slice(
                &matcher,
                bytes,
                UTF8(|n, _| {
                    hits.push(n);
                    Ok(true)
                }),
            )
            .unwrap();
        assert_eq!(hits, [1, 4]);
        hits.clear();
        searcher
            .search_reader(
                &matcher,
                &bytes[..],
                UTF8(|n, _| {
                    hits.push(n);
                    Ok(true)
                }),
            )
            .unwrap();
        assert_eq!(hits, [1, 4]);
    }
}
