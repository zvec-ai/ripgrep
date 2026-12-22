//! The process API keeps parsing, matching and printing in ripgrep.
//! Hosts may filter entries, provide extracted text or supply Git blobs.
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    Selection,
    flags::{HiArgs, Mode},
    haystack::{Haystack, HaystackBuilder},
    search::{PatternMatcher, Reporter, SearchWorker},
};
use anyhow::Result;

/// These options are only recognized by the embedded CLI. Process them in
/// lexopt so flag values, config files and the -- delimiter keep rg semantics.
#[derive(Debug, Default)]
pub(crate) struct Extensions {
    pub(crate) revision: Option<String>,
    pub(crate) limit: Option<u64>,
    pub(crate) modified_after: Option<String>,
    pub(crate) modified_before: Option<String>,
}

impl Extensions {
    pub(crate) fn recognizes(name: &str) -> bool {
        matches!(
            name,
            "rev" | "limit" | "modified-after" | "modified-before" | "mode"
        )
    }

    pub(crate) fn set(&mut self, name: &str, value: OsString) -> Result<()> {
        let value = value
            .into_string()
            .map_err(|_| anyhow::anyhow!("--{name} requires UTF-8"))?;
        match name {
            "rev" => {
                anyhow::ensure!(
                    !value.trim().is_empty() && !value.starts_with('-'),
                    "invalid --rev value"
                );
                anyhow::ensure!(
                    self.revision.is_none(),
                    "--rev may only be given once"
                );
                self.revision = Some(value);
            }
            "limit" => {
                let n = value.parse::<u64>().unwrap_or(0);
                anyhow::ensure!(n > 0, "--limit requires a positive integer");
                self.limit = Some(n);
            }
            "modified-after" => self.modified_after = Some(value),
            "modified-before" => self.modified_before = Some(value),
            "mode" => anyhow::ensure!(
                matches!(value.as_str(), "auto" | "direct" | "server"),
                "invalid --mode value: {value}"
            ),
            _ => unreachable!(),
        }
        Ok(())
    }
}

/// Decoded text supplied by an embedding application for a single file.
#[derive(Debug, Default)]
pub struct SourceText {
    /// The exact bytes to search.
    pub bytes: Vec<u8>,
    /// Physical pages in the decoded text, if available.
    pub pages: grep::printer::PageMap,
}

type Filter = dyn Fn(&ignore::DirEntry) -> bool + Send + Sync;
pub(crate) type Source =
    dyn Fn(&Path) -> io::Result<Option<SourceText>> + Send + Sync;

/// Typed inputs for a library search. Paths and pattern files are resolved
/// against the supplied root. An empty pattern list with no files lists paths.
#[derive(Default)]
pub struct SearchOptions {
    pub search: crate::SearchConfig,
    /// Use the same snapshot and binary policies as a CLI revision query.
    pub revision: Option<String>,
    pub walk: crate::WalkConfig,
    pub paths: Vec<PathBuf>,
    pub pattern_files: Vec<PathBuf>,
    pub ignore_files: Vec<PathBuf>,
    /// Ordered (pattern, case-insensitive) overrides.
    pub globs: Vec<(String, bool)>,
    pub file_types: Vec<String>,
    pub excluded_file_types: Vec<String>,
    pub threads: usize,
    /// The caller supplies decoded bytes and needs their exact offsets.
    pub raw: bool,
}

/// A query compiled once for all search workers.
pub struct Plan {
    pub(crate) args: HiArgs,
    matcher: Option<PatternMatcher>,
    filter: Option<Arc<Filter>>,
    pub(crate) source: Option<Box<Source>>,
}

impl Plan {
    /// Compile without process configuration, stdio probes or global handlers.
    pub fn compile(
        root: &Path,
        patterns: &[String],
        options: SearchOptions,
    ) -> Result<Self> {
        Self::from_args(HiArgs::for_library(root, patterns, options)?)
    }

    pub fn matches_possible(&self) -> bool {
        self.args.matches_possible()
    }

    pub(crate) fn from_args(args: HiArgs) -> Result<Self> {
        let matcher = if matches!(args.mode(), Mode::Files) {
            None
        } else {
            Some(args.matcher()?)
        };
        Ok(Self { args, matcher, filter: None, source: None })
    }

    pub fn revision(&self) -> Option<&str> {
        self.args.extra.revision.as_deref()
    }

    pub fn is_listing(&self) -> bool {
        matches!(self.args.mode(), Mode::Files)
    }

    pub fn selection(&self) -> Selection<'_> {
        self.args.selection()
    }

    /// Each worker has independent scratch space and a caller-supplied reporter.
    pub fn worker<P: Reporter>(&self, printer: P) -> Result<SearchWorker<P>> {
        let matcher = self
            .matcher
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no pattern for --files"))?;
        self.args.search_worker(
            matcher.clone(),
            self.args.searcher()?,
            printer,
        )
    }

    /// The host parses timestamps in the same timezone as its other APIs.
    pub fn modified_range(&self) -> (Option<&str>, Option<&str>) {
        let extra = &self.args.extra;
        (extra.modified_after.as_deref(), extra.modified_before.as_deref())
    }

    /// Prune directories before descent. Also applies to explicit files.
    pub fn filter_entry(
        &mut self,
        filter: impl Fn(&ignore::DirEntry) -> bool + Send + Sync + 'static,
    ) {
        self.filter = Some(Arc::new(filter));
    }

    /// Return None to use the normal file search (including mmap). Explicit
    /// preprocessing, decompression and transcoding take precedence.
    pub fn set_source(
        &mut self,
        source: impl Fn(&Path) -> io::Result<Option<SourceText>>
        + Send
        + Sync
        + 'static,
    ) {
        if self.args.allows_source() {
            self.source = Some(Box::new(source));
        }
    }

    /// Build a serial or parallel walker with the plan's filters already installed.
    pub fn walk(&self) -> Result<ignore::WalkBuilder> {
        let mut walker = self.args.walk_builder()?;
        if let Some(filter) = self.filter.clone() {
            walker.filter_entry(move |entry| filter(entry));
        }
        Ok(walker)
    }

    /// Visit entries with the same per-thread worker reuse as native search.
    /// Single-threaded callers keep their worker. Parallel visitors each get
    /// a private clone and can stop all traversal by returning Quit.
    /// Passing previously selected files skips directory descent and filtering.
    /// This is for resuming a search, not for selecting new input paths.
    pub fn visit<W: Clone + Send>(
        &self,
        selected_files: Option<&[PathBuf]>,
        worker: &mut W,
        visit: impl Fn(
            &mut W,
            Result<ignore::DirEntry, ignore::Error>,
        ) -> ignore::WalkState
        + Sync,
    ) -> Result<()> {
        let builder = match selected_files {
            None => self.walk()?,
            Some([]) => return Ok(()),
            Some(files) => {
                let mut builder = ignore::WalkBuilder::from_iter(files);
                builder
                    .standard_filters(false)
                    .max_depth(Some(0))
                    .threads(self.args.threads());
                builder
            }
        };
        if self.args.threads() == 1
            || selected_files.is_some_and(|files| files.len() == 1)
        {
            for entry in builder.build() {
                if matches!(visit(worker, entry), ignore::WalkState::Quit) {
                    break;
                }
            }
        } else {
            builder.build_parallel().run(|| {
                let mut worker = worker.clone();
                let visit = &visit;
                Box::new(move |entry| visit(&mut worker, entry))
            });
        }
        Ok(())
    }

    pub(crate) fn haystack(
        &self,
        builder: &HaystackBuilder,
        result: Result<ignore::DirEntry, ignore::Error>,
    ) -> Option<Haystack> {
        // ignore intentionally skips filter_entry for explicit roots.
        if let Ok(entry) = &result
            && entry.depth() == 0
            && self.filter.as_ref().is_some_and(|filter| !filter(entry))
        {
            return None;
        }
        builder.build_from_result(result)
    }

    pub fn print_worktree(&self) -> Result<bool> {
        let args = &self.args;
        match args.mode() {
            Mode::Search(_) if !args.matches_possible() => Ok(false),
            Mode::Search(mode) if args.threads() == 1 => {
                crate::search(self, mode)
            }
            Mode::Search(mode) => crate::search_parallel(self, mode),
            Mode::Files if args.threads() == 1 => crate::files(self),
            Mode::Files => crate::files_parallel(self),
            _ => unreachable!("only queries produce a plan"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Input, SearchResult};
    use grep::{
        matcher::Matcher,
        searcher::{Searcher, sinks::UTF8},
    };

    #[derive(Default)]
    struct Lines(Vec<(u64, String)>);

    impl Reporter for Lines {
        fn report<M: Matcher>(
            &mut self,
            _: &Path,
            matcher: &M,
            searcher: &mut Searcher,
            input: Input<'_>,
        ) -> io::Result<SearchResult> {
            let before = self.0.len();
            input.search(
                searcher,
                matcher,
                UTF8(|n, line| {
                    self.0.push((n, line.to_owned()));
                    Ok(true)
                }),
            )?;
            Ok(SearchResult::from_match(self.0.len() != before))
        }
    }

    #[test]
    fn library_worker_reuses_the_plan_for_streams_and_bytes() {
        let mut options = SearchOptions::default();
        options.search.case = crate::CaseMode::Insensitive;
        options.globs.push(("*.RS".to_owned(), true));
        let plan =
            Plan::compile(Path::new("."), &["needle".to_owned()], options)
                .unwrap();
        let path = Path::new("src/lib.rs");
        assert!(plan.selection().accepts(path, false, 2));
        assert!(!plan.selection().accepts(Path::new("README.md"), false, 1));
        let mut worker = plan.worker(Lines::default()).unwrap();
        worker.search_reader(path, &mut &b"skip\nNeedle\n"[..]).unwrap();
        worker.search_bytes(path, b"NEEDLE\n").unwrap();
        assert_eq!(
            worker.printer().0,
            [(2, "Needle\n".into()), (1, "NEEDLE\n".into())]
        );
    }

    #[test]
    fn library_revision_uses_git_binary_detection() {
        let mut options = SearchOptions {
            revision: Some("HEAD".to_owned()),
            ..SearchOptions::default()
        };
        options.search.ban_nul = true;
        let path = Path::new("file");
        let plan = Plan::compile(Path::new("."), &["needle".into()], options)
            .unwrap();
        assert_eq!(plan.revision(), Some("HEAD"));
        let mut worker = plan.worker(Lines::default()).unwrap();
        worker.search_bytes(path, b"\x00\nneedle\n").unwrap();
        assert!(worker.printer().0.is_empty());
        let mut bytes = vec![b'x'; 8000];
        bytes.extend_from_slice(b"\x00\nneedle\n");
        worker.search_bytes(path, &bytes).unwrap();
        assert_eq!(worker.printer().0, [(2, "needle\n".into())]);
    }

    #[test]
    fn listing_uses_root_relative_paths_without_reading_stdin() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let options = SearchOptions {
            paths: vec!["Cargo.toml".into()],
            ..SearchOptions::default()
        };
        let plan = Plan::compile(root, &[], options).unwrap();
        assert!(plan.is_listing());
        let files: Vec<_> = plan
            .walk()
            .unwrap()
            .build()
            .map(|entry| entry.unwrap().into_path())
            .collect();
        assert_eq!(files, [root.join("Cargo.toml")]);
    }
}
