/*!
Defines a very high level "search worker" abstraction.

A search worker manages the high level interaction points between the matcher
(i.e., which regex engine is used), the searcher (i.e., how data is actually
read and matched using the regex engine) and the printer. For example, the
search worker is where things like preprocessors or decompression happens.
*/

use std::{io, path::Path};

use {grep::matcher::Matcher, termcolor::WriteColor};

/// The configuration for the search worker.
///
/// Among a few other things, the configuration primarily controls the way we
/// show search results to users at a very high level.
#[derive(Clone, Debug)]
struct Config {
    preprocessor: Option<std::path::PathBuf>,
    preprocessor_globs: ignore::overrides::Override,
    search_zip: bool,
    raw_snapshot: bool,
    binary_implicit: grep::searcher::BinaryDetection,
    binary_explicit: grep::searcher::BinaryDetection,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            preprocessor: None,
            preprocessor_globs: ignore::overrides::Override::empty(),
            search_zip: false,
            raw_snapshot: false,
            binary_implicit: grep::searcher::BinaryDetection::none(),
            binary_explicit: grep::searcher::BinaryDetection::none(),
        }
    }
}

/// A builder for configuring and constructing a search worker.
#[derive(Clone, Debug)]
pub(crate) struct SearchWorkerBuilder {
    config: Config,
    command_builder: grep::cli::CommandReaderBuilder,
}

impl Default for SearchWorkerBuilder {
    fn default() -> SearchWorkerBuilder {
        SearchWorkerBuilder::new()
    }
}

impl SearchWorkerBuilder {
    /// Create a new builder for configuring and constructing a search worker.
    pub(crate) fn new() -> SearchWorkerBuilder {
        let mut command_builder = grep::cli::CommandReaderBuilder::new();
        command_builder.async_stderr(true);

        SearchWorkerBuilder { config: Config::default(), command_builder }
    }

    pub(crate) fn raw_snapshot(&mut self, yes: bool) -> &mut Self {
        self.config.raw_snapshot = yes;
        self
    }

    /// Create a new search worker using the given searcher, matcher and
    /// printer.
    pub(crate) fn build<P>(
        &self,
        matcher: PatternMatcher,
        searcher: grep::searcher::Searcher,
        printer: P,
        remaining: Option<u64>,
    ) -> SearchWorker<P> {
        let config = self.config.clone();
        let command_builder = self.command_builder.clone();
        let decomp_builder = config.search_zip.then(|| {
            let mut decomp_builder =
                grep::cli::DecompressionReaderBuilder::new();
            decomp_builder.async_stderr(true);
            decomp_builder
        });
        SearchWorker {
            config,
            remaining,
            command_builder,
            decomp_builder,
            matcher,
            searcher,
            printer,
        }
    }

    /// Set the path to a preprocessor command.
    ///
    /// When this is set, instead of searching files directly, the given
    /// command will be run with the file path as the first argument, and the
    /// output of that command will be searched instead.
    pub(crate) fn preprocessor(
        &mut self,
        cmd: Option<std::path::PathBuf>,
    ) -> anyhow::Result<&mut SearchWorkerBuilder> {
        if let Some(ref prog) = cmd {
            let bin = grep::cli::resolve_binary(prog)?;
            self.config.preprocessor = Some(bin);
        } else {
            self.config.preprocessor = None;
        }
        Ok(self)
    }

    /// Set the globs for determining which files should be run through the
    /// preprocessor. By default, with no globs and a preprocessor specified,
    /// every file is run through the preprocessor.
    pub(crate) fn preprocessor_globs(
        &mut self,
        globs: ignore::overrides::Override,
    ) -> &mut SearchWorkerBuilder {
        self.config.preprocessor_globs = globs;
        self
    }

    /// Enable the decompression and searching of common compressed files.
    ///
    /// When enabled, if a particular file path is recognized as a compressed
    /// file, then it is decompressed before searching.
    ///
    /// Note that if a preprocessor command is set, then it overrides this
    /// setting.
    pub(crate) fn search_zip(
        &mut self,
        yes: bool,
    ) -> &mut SearchWorkerBuilder {
        self.config.search_zip = yes;
        self
    }

    /// Set the binary detection that should be used when searching files
    /// found via a recursive directory search.
    ///
    /// Generally, this binary detection may be
    /// `grep::searcher::BinaryDetection::quit` if we want to skip binary files
    /// completely.
    ///
    /// By default, no binary detection is performed.
    pub(crate) fn binary_detection_implicit(
        &mut self,
        detection: grep::searcher::BinaryDetection,
    ) -> &mut SearchWorkerBuilder {
        self.config.binary_implicit = detection;
        self
    }

    /// Set the binary detection that should be used when searching files
    /// explicitly supplied by an end user.
    ///
    /// Generally, this binary detection should NOT be
    /// `grep::searcher::BinaryDetection::quit`, since we never want to
    /// automatically filter files supplied by the end user.
    ///
    /// By default, no binary detection is performed.
    pub(crate) fn binary_detection_explicit(
        &mut self,
        detection: grep::searcher::BinaryDetection,
    ) -> &mut SearchWorkerBuilder {
        self.config.binary_explicit = detection;
        self
    }
}

/// The result of executing a search.
///
/// Generally speaking, the "result" of a search is sent to a printer, which
/// writes results to an underlying writer such as stdout or a file. However,
/// every search also has some aggregate statistics or meta data that may be
/// useful to higher level routines.
#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    has_match: bool,
    match_count: u64,
    stats: Option<grep::printer::Stats>,
}

impl SearchResult {
    /// Report whether a custom sink selected anything in this input.
    pub fn from_match(has_match: bool) -> Self {
        Self { has_match, match_count: u64::from(has_match), stats: None }
    }

    /// Whether the search found a match or not.
    pub(crate) fn has_match(&self) -> bool {
        self.has_match
    }

    /// Return aggregate search statistics for a single search, if available.
    ///
    /// It can be expensive to compute statistics, so these are only present
    /// if explicitly enabled in the printer provided by the caller.
    pub(crate) fn stats(&self) -> Option<&grep::printer::Stats> {
        self.stats.as_ref()
    }
}

/// The pattern matcher used by a search worker.
#[derive(Clone, Debug)]
pub(crate) enum PatternMatcher {
    RustRegex(grep::regex::RegexMatcher),
    #[cfg(feature = "pcre2")]
    PCRE2(grep::pcre2::RegexMatcher),
}

/// The printer used by a search worker.
///
/// The `W` type parameter refers to the type of the underlying writer.
#[derive(Clone, Debug)]
pub(crate) enum Printer<W> {
    /// Use the standard printer, which supports the classic grep-like format.
    Standard(grep::printer::Standard<W>),
    /// Use the summary printer, which supports aggregate displays of search
    /// results.
    Summary(grep::printer::Summary<W>),
    /// A JSON printer, which emits results in the JSON Lines format.
    JSON(grep::printer::JSON<W>),
}

impl<W: WriteColor> Printer<W> {
    /// Return a mutable reference to the underlying printer's writer.
    pub(crate) fn get_mut(&mut self) -> &mut W {
        match *self {
            Printer::Standard(ref mut p) => p.get_mut(),
            Printer::Summary(ref mut p) => p.get_mut(),
            Printer::JSON(ref mut p) => p.get_mut(),
        }
    }
}

/// A worker for executing searches.
///
/// It is intended for a single worker to execute many searches, and is
/// generally intended to be used from a single thread. When searching using
/// multiple threads, it is better to create a new worker for each thread.
#[derive(Clone, Debug)]
pub struct SearchWorker<P> {
    remaining: Option<u64>,
    config: Config,
    command_builder: grep::cli::CommandReaderBuilder,
    /// This is `None` when `search_zip` is not enabled, since in this case it
    /// can never be used. We do this because building the reader can sometimes
    /// do non-trivial work (like resolving the paths of decompression binaries
    /// on Windows).
    decomp_builder: Option<grep::cli::DecompressionReaderBuilder>,
    matcher: PatternMatcher,
    searcher: grep::searcher::Searcher,
    printer: P,
}

impl<P: Reporter> SearchWorker<P> {
    /// Execute a search over the given haystack.
    pub(crate) fn search(
        &mut self,
        haystack: &crate::haystack::Haystack,
        source: Option<&crate::api::Source>,
    ) -> io::Result<SearchResult> {
        let bin = if haystack.is_explicit() {
            self.config.binary_explicit.clone()
        } else {
            self.config.binary_implicit.clone()
        };
        let path = haystack.path();
        log::trace!("{}: binary detection: {:?}", path.display(), bin);

        self.searcher.set_binary_detection(bin);
        if haystack.is_stdin() {
            self.execute(path, Input::Reader(&mut io::stdin().lock()))
        } else if let Some(read) = source
            && let Some(source) = read(path)?
        {
            self.execute(path, Input::Source(&source))
        } else if self.should_preprocess(path) {
            self.search_preprocessor(path)
        } else if self.should_decompress(path) {
            self.search_decompress(path)
        } else if self.decomp_builder.is_some() {
            self.search_decompress_by_magic(path)
        } else {
            self.search_path(path)
        }
    }

    /// Search already decoded source bytes without reopening a worktree path.
    pub fn search_bytes(
        &mut self,
        path: &Path,
        bytes: &[u8],
    ) -> io::Result<SearchResult> {
        use bstr::ByteSlice;
        use grep::searcher::BinaryDetection;
        let detection = self.config.binary_implicit.clone();
        if self.config.raw_snapshot && detection == BinaryDetection::quit(0) {
            // Git's default binary heuristic examines only the first 8000 bytes.
            if bytes[..bytes.len().min(8000)].find_byte(0).is_some() {
                return Ok(SearchResult::default());
            }
            self.searcher.set_binary_detection(BinaryDetection::none());
        } else {
            self.searcher.set_binary_detection(detection);
        }
        self.execute(path, Input::Bytes(bytes))
    }

    /// Search a host-provided stream. The path only labels the results.
    pub fn search_reader(
        &mut self,
        path: &Path,
        rdr: &mut dyn io::Read,
    ) -> io::Result<SearchResult> {
        self.searcher
            .set_binary_detection(self.config.binary_implicit.clone());
        self.execute(path, Input::Reader(rdr))
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.remaining == Some(0)
    }

    /// Return a mutable reference to the underlying printer.
    pub fn printer(&mut self) -> &mut P {
        &mut self.printer
    }

    /// Returns true if and only if the given file path should be
    /// decompressed before searching.
    fn should_decompress(&self, path: &Path) -> bool {
        self.decomp_builder.as_ref().is_some_and(|decomp_builder| {
            decomp_builder.get_matcher().has_command(path)
        })
    }

    /// Returns true if and only if the given file path should be run through
    /// the preprocessor.
    fn should_preprocess(&self, path: &Path) -> bool {
        if !self.config.preprocessor.is_some() {
            return false;
        }
        if self.config.preprocessor_globs.is_empty() {
            return true;
        }
        !self.config.preprocessor_globs.matched(path, false).is_ignore()
    }

    /// Search the given file path by first asking the preprocessor for the
    /// data to search instead of opening the path directly.
    fn search_preprocessor(
        &mut self,
        path: &Path,
    ) -> io::Result<SearchResult> {
        use std::{fs::File, process::Stdio};

        let bin = self.config.preprocessor.as_ref().unwrap();
        let mut cmd = std::process::Command::new(bin);
        cmd.arg(path).stdin(Stdio::from(File::open(path)?));

        let mut rdr = self.command_builder.build(&mut cmd).map_err(|err| {
            io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "preprocessor command could not start: '{cmd:?}': {err}",
                ),
            )
        })?;
        let result =
            self.execute(path, Input::Reader(&mut rdr)).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::Other,
                    format!("preprocessor command failed: '{cmd:?}': {err}"),
                )
            });
        let close_result = rdr.close();
        let search_result = result?;
        close_result?;
        Ok(search_result)
    }

    /// Attempt to decompress the data at the given file path and search the
    /// result. If the given file path isn't recognized as a compressed file,
    /// then search it without doing any decompression.
    fn search_decompress(&mut self, path: &Path) -> io::Result<SearchResult> {
        let Some(ref decomp_builder) = self.decomp_builder else {
            return self.search_path(path);
        };
        let mut rdr = decomp_builder.build(path)?;
        let result = self.execute(path, Input::Reader(&mut rdr));
        let close_result = rdr.close();
        let search_result = result?;
        close_result?;
        Ok(search_result)
    }

    /// Inspect a file whose extension did not match a decompression rule,
    /// then search either decompressed data or the original data. This makes
    /// `-z` pay for one small header read in this bucket, but it never causes
    /// a second `File::open`. Unmatched files use the same buffered
    /// `Read`-based path as compressed and preprocessed input instead of the
    /// mmap fast path. Files with recognized extensions remain unaffected.
    fn search_decompress_by_magic(
        &mut self,
        path: &Path,
    ) -> io::Result<SearchResult> {
        let Some(ref decomp_builder) = self.decomp_builder else {
            return self.search_path(path);
        };
        let Some(mut rdr) = decomp_builder.build_by_magic(path).map_err(|err| {
            io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "decompression reader could not be built for '{}': {err}",
                    path.display(),
                ),
            )
        })?
        else {
            return self.search_path(path);
        };
        let result = self.execute(path, Input::Reader(&mut rdr));
        let close_result = rdr.close();
        let search_result = result?;
        close_result?;
        Ok(search_result)
    }

    /// Search the contents of the given file path.
    fn search_path(&mut self, path: &Path) -> io::Result<SearchResult> {
        self.execute(path, Input::File(path))
    }

    fn execute(
        &mut self,
        path: &Path,
        input: Input<'_>,
    ) -> io::Result<SearchResult> {
        use self::PatternMatcher::*;
        let (searcher, printer) = (&mut self.searcher, &mut self.printer);
        // --limit is a global budget on the single worker, while -m applies
        // independently to each file. Neither changes the normal rg path.
        if let Some(n) = self.remaining {
            searcher.set_max_matches(Some(
                searcher.max_matches().map_or(n, |m| m.min(n)),
            ));
        }
        let result = match &self.matcher {
            RustRegex(m) => printer.report(path, m, searcher, input),
            #[cfg(feature = "pcre2")]
            PCRE2(m) => printer.report(path, m, searcher, input),
        }?;
        if let Some(ref mut remaining) = self.remaining {
            *remaining = remaining.saturating_sub(result.match_count);
        }
        Ok(result)
    }
}

/// Keep files on the fast path and never reopen a path for in-memory data.
pub enum Input<'a> {
    File(&'a Path),
    Reader(&'a mut dyn io::Read),
    Bytes(&'a [u8]),
    Source(&'a crate::SourceText),
}

impl Input<'_> {
    /// Search the input once with the reporter's sink.
    #[inline]
    pub fn search<M: Matcher, S: grep::searcher::Sink<Error = io::Error>>(
        self,
        searcher: &mut grep::searcher::Searcher,
        matcher: &M,
        sink: S,
    ) -> io::Result<()> {
        match self {
            Self::File(path) => searcher.search_path(matcher, path, sink),
            Self::Reader(rdr) => searcher.search_reader(matcher, rdr, sink),
            Self::Bytes(bytes) => searcher.search_slice(matcher, bytes, sink),
            Self::Source(source) => {
                searcher.search_decoded_slice(matcher, &source.bytes, sink)
            }
        }
    }
}

/// Connect a worker's matcher and input to a native printer or a custom sink.
pub trait Reporter {
    fn report<M: Matcher>(
        &mut self,
        path: &Path,
        matcher: &M,
        searcher: &mut grep::searcher::Searcher,
        input: Input<'_>,
    ) -> io::Result<SearchResult>;
}

impl<W: WriteColor> Reporter for Printer<W> {
    fn report<M: Matcher>(
        &mut self,
        path: &Path,
        matcher: &M,
        searcher: &mut grep::searcher::Searcher,
        input: Input<'_>,
    ) -> io::Result<SearchResult> {
        macro_rules! search {
            ($printer:expr, $stats:expr $(, $set_map:ident)?) => {{
                let mut sink = $printer.sink_with_path(matcher, path);
                $(if let Input::Source(source) = &input {
                    sink.$set_map(&source.pages);
                })?
                input.search(searcher, matcher, &mut sink)?;
                Ok(SearchResult {
                    has_match: sink.has_match(),
                    match_count: sink.match_count(),
                    stats: $stats(sink.stats()).cloned(),
                })
            }};
        }
        match self {
            Printer::Standard(p) => {
                search!(p, std::convert::identity, set_page_map)
            }
            Printer::Summary(p) => search!(p, std::convert::identity),
            Printer::JSON(p) => search!(p, Some, set_page_map),
        }
    }
}
