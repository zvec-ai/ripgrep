//! The process API keeps parsing, matching and printing in ripgrep.
//! Hosts may filter entries, provide extracted text or supply Git blobs.
use std::{ffi::OsString, io, path::Path, sync::Arc};

use crate::{
    Selection,
    flags::{HiArgs, Mode},
    haystack::{Haystack, HaystackBuilder},
    search::{PatternMatcher, Printer, SearchWorker},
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

type Filter = dyn Fn(&ignore::DirEntry) -> bool + Send + Sync;
pub(crate) type Source =
    dyn Fn(&Path) -> io::Result<Option<Vec<u8>>> + Send + Sync;

/// A query compiled once for all search workers.
pub struct Plan {
    pub(crate) args: HiArgs,
    matcher: Option<PatternMatcher>,
    filter: Option<Arc<Filter>>,
    pub(crate) source: Option<Box<Source>>,
}

impl Plan {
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

    pub(crate) fn worker<W: termcolor::WriteColor>(
        &self,
        printer: Printer<W>,
    ) -> Result<SearchWorker<W>> {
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
        source: impl Fn(&Path) -> io::Result<Option<Vec<u8>>>
        + Send
        + Sync
        + 'static,
    ) {
        if self.args.allows_source() {
            self.source = Some(Box::new(source));
        }
    }

    pub(crate) fn walk_builder(&self) -> Result<ignore::WalkBuilder> {
        let mut walker = self.args.walk_builder()?;
        if let Some(filter) = self.filter.clone() {
            walker.filter_entry(move |entry| filter(entry));
        }
        Ok(walker)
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
