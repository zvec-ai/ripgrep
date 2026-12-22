use std::ops::Range;

/// Physical page numbers for byte ranges in a single decoded document.
#[derive(Debug, Default)]
pub struct PageMap(Vec<(Range<usize>, u32)>);

impl PageMap {
    /// Append a nonempty, non-overlapping range in ascending byte order.
    /// Generated separators can be left unmapped.
    pub fn push(&mut self, range: Range<usize>, page: u32) {
        debug_assert!(!range.is_empty());
        if let Some((last, number)) = self.0.last_mut() {
            debug_assert!(last.end <= range.start);
            if *number == page && last.end == range.start {
                last.end = range.end;
                return;
            }
        }
        self.0.push((range, page));
    }

    /// Match ranges are relative to the beginning of the reported bytes.
    /// Inverted matches have no submatches, so use the selected line.
    pub(crate) fn pages(
        &self,
        offset: u64,
        ranges: impl IntoIterator<Item = Range<usize>>,
        fallback_len: usize,
    ) -> Vec<u32> {
        let mut pages = vec![];
        if self.0.is_empty() {
            return pages;
        }
        let offset = offset as usize;
        for r in ranges {
            self.collect(offset + r.start..offset + r.end, &mut pages);
        }
        if pages.is_empty() {
            self.collect(offset..offset + fallback_len, &mut pages);
        }
        pages.sort_unstable();
        pages.dedup();
        pages
    }

    fn collect(&self, range: Range<usize>, pages: &mut Vec<u32>) {
        let first = self.0.partition_point(|(r, _)| r.end <= range.start);
        let mut spans =
            self.0[first..].iter().take_while(|(r, _)| r.start < range.end);
        if let Some((_, page)) = spans.next() {
            pages.push(*page);
            pages.extend(spans.map(|(_, page)| *page));
        } else {
            // Zero-width hits and generated separators belong to the block
            // at or preceding the position, or the first block at the start.
            let next = self.0.partition_point(|(r, _)| r.start <= range.start);
            pages.push(self.0[next.saturating_sub(1)].1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PageMap;

    #[test]
    fn pages_follow_submatches_and_generated_separators() {
        let mut map = PageMap::default();
        map.push(1..4, 1);
        map.push(6..9, 2);
        map.push(9..12, 3);
        assert_eq!(map.pages(1, [0..1, 1..2, 8..9], 11), [1, 3]);
        assert_eq!(map.pages(4, [0..2, 2..2], 5), [1, 2]);
        assert_eq!(map.pages(6, [], 6), [2, 3]);
    }
}
