//! Bridge between ripgrep's CLI and a host-provided source of file bytes.
//! Filesystem and stdin searches do not construct these types.

use std::{
    ffi::OsString,
    ops::ControlFlow,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::Result;
use termcolor::Buffer;

use crate::{
    Plan,
    flags::Mode,
    search::{SearchResult, SearchWorker},
};

/// Only apply these filters to descendants, not explicit file arguments.
pub struct Selection<'a> {
    pub paths: &'a [PathBuf],
    pub threads: usize,
    pub max_filesize: Option<u64>,
    pub max_depth: Option<usize>,
    pub globs: &'a ignore::overrides::Override,
    pub types: &'a ignore::types::Types,
}

impl Selection<'_> {
    pub fn accepts(&self, path: &Path, dir: bool, depth: usize) -> bool {
        if self.max_depth.is_some_and(|max| depth > max) {
            return false;
        }
        // An explicit glob overrides type filters in ignore's walker.
        match self.globs.matched(path, dir) {
            ignore::Match::Ignore(_) => false,
            ignore::Match::Whitelist(_) => true,
            ignore::Match::None => !self.types.matched(path, dir).is_ignore(),
        }
    }
}

pub struct Output {
    result: SearchResult,
    buffer: Option<Buffer>,
    exhausted: bool,
}

/// Clone once per worker, then reuse the compiled matcher and printer.
#[derive(Clone)]
pub struct Worker {
    inner: SearchWorker<Buffer>,
    prefix: OsString,
    empty: Buffer,
}

impl Worker {
    pub fn search(
        &mut self,
        path: &Path,
        bytes: &[u8],
    ) -> Result<Option<Output>> {
        let mut label = self.prefix.clone();
        label.push(path);
        let result = self.inner.search_bytes(Path::new(&label), bytes)?;
        let buf = self.inner.printer().get_mut();
        if buf.is_empty() && !result.has_match() && result.stats().is_none() {
            return Ok(None);
        }
        let buffer = (!buf.is_empty())
            .then(|| std::mem::replace(buf, self.empty.clone()));
        Ok(Some(Output { result, buffer, exhausted: self.inner.exhausted() }))
    }
}

impl Plan {
    fn revision_prefix(&self) -> Result<OsString> {
        let rev = self
            .revision()
            .ok_or_else(|| anyhow::anyhow!("expected a revision"))?;
        Ok(OsString::from(format!("{rev}:")))
    }

    /// In quiet mode a single hit is enough unless statistics are requested.
    /// A size limit makes eligibility path-dependent for identical blobs.
    pub fn first_blob_only(&self) -> bool {
        self.args.quit_after_match() && self.selection().max_filesize.is_none()
    }

    pub fn print_paths(&self, paths: &[PathBuf]) -> Result<bool> {
        let args = &self.args;
        if !args.quiet() {
            let prefix = self.revision_prefix()?;
            let mut printer = args.path_printer_builder().build(args.stdout());
            for path in paths {
                let mut label = prefix.clone();
                label.push(path);
                printer.write(Path::new(&label))?;
            }
        }
        Ok(!paths.is_empty())
    }

    /// Buffer whole files for ordered output. The host selects and reads blobs.
    pub fn print_blobs(
        &self,
        scan: impl FnOnce(
            Worker,
            &mut dyn FnMut(Output) -> Result<ControlFlow<()>>,
        ) -> Result<()>,
    ) -> Result<bool> {
        let started = Instant::now();
        let args = &self.args;
        let Mode::Search(mode) = args.mode() else {
            anyhow::bail!("expected a search");
        };
        let writer = args.buffer_writer();
        let worker = Worker {
            inner: self.worker(args.printer(mode, writer.buffer()))?,
            empty: writer.buffer(),
            prefix: self.revision_prefix()?,
        };
        let mut matched = false;
        let mut stats = args.stats();
        scan(worker, &mut |output| {
            matched |= output.result.has_match();
            if let (Some(total), Some(file)) =
                (&mut stats, output.result.stats())
            {
                *total += file;
            }
            if let Some(buffer) = output.buffer {
                writer.print(&buffer)?;
            }
            Ok(if output.exhausted || (matched && args.quit_after_match()) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            })
        })?;
        if let Some(total) = stats {
            crate::print_stats(mode, &total, started, &mut args.stdout())?;
        }
        Ok(matched)
    }
}
