use super::{Budget, SearchMatch, matcher::Matcher};
use crate::{
    error::Result,
    media::{BINARY_SAMPLE_SIZE, has_binary_markers},
    state::Mirror,
};
use encoding_rs::{DecoderResult, Encoding, UTF_8};
use memchr::{memchr, memchr_iter, memrchr};
use std::{
    fs::File,
    io::{self, Read},
    ops::ControlFlow,
    path::Path,
};

pub(super) const MAX_FILE_SIZE: u64 = 20 * 1024 * 1024;
const CHUNK_SIZE: usize = 256 * 1024;
const BUFFER_MAX: usize = 1024 * 1024;
const LONG_LINE_CAP: usize = 256 * 1024;
const PREVIEW_MAX_CHARS: usize = 2000;

pub(super) struct Worker {
    matcher: Matcher,
    buffer: Vec<u8>,
    decoded: Vec<u8>,
}

impl Worker {
    pub(super) fn new(matcher: &Matcher) -> Self {
        Self {
            matcher: matcher.clone(),
            buffer: Vec::new(),
            decoded: Vec::new(),
        }
    }

    pub(super) fn search_mirror(
        &self,
        mirror: &Mirror,
        display: &str,
        limit: usize,
        budget: &Budget,
    ) -> Result<Vec<SearchMatch>> {
        if limit == 0 || mirror.text.is_empty() || budget.is_stopped() {
            return Ok(vec![]);
        }
        if self.matcher.needs_whole_file() {
            return scan_whole_text(
                &self.matcher,
                &mirror.text,
                display,
                Some(mirror),
                limit,
                budget,
            );
        }
        let mut matches = Vec::new();
        scan_single_line_chunk(
            &self.matcher,
            &mirror.text,
            1,
            true,
            display,
            Some(mirror),
            limit,
            &mut matches,
        )?;
        Ok(matches)
    }

    pub(super) fn search_file(
        &mut self,
        path: &Path,
        encoding: Option<&str>,
        limit: usize,
        budget: &Budget,
    ) -> Result<Vec<SearchMatch>> {
        let result = self.search_file_inner(path, encoding, limit, budget);
        if self.buffer.capacity() > BUFFER_MAX {
            self.buffer = Vec::new();
        }
        if self.decoded.capacity() > BUFFER_MAX {
            self.decoded = Vec::new();
        }
        result
    }

    fn search_file_inner(
        &mut self,
        path: &Path,
        encoding: Option<&str>,
        limit: usize,
        budget: &Budget,
    ) -> Result<Vec<SearchMatch>> {
        if limit == 0 || budget.is_stopped() {
            return Ok(vec![]);
        }
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error.into()),
        };
        let size = match file.metadata() {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error.into()),
        };
        if size == 0 || size > MAX_FILE_SIZE {
            return Ok(vec![]);
        }

        self.buffer.clear();
        let initial_want = (size as usize).min(CHUNK_SIZE);
        let read = read_fill(&mut file, &mut self.buffer, initial_want)?;
        if read == 0 {
            return Ok(vec![]);
        }
        let mut eof = (read as u64) >= size || read < initial_want;

        // Match ripgrep's BOM rule: a BOM overrides the requested encoding unless `none`.
        let (enc, bom_len) = match encoding {
            Some("none") => (UTF_8, 0),
            label => Encoding::for_bom(&self.buffer).unwrap_or_else(|| {
                let enc = label.and_then(|l| Encoding::for_label(l.as_bytes()));
                (enc.unwrap_or(UTF_8), 0)
            }),
        };
        let after_bom = &self.buffer[bom_len..];
        let sniff_len = after_bom.len().min(BINARY_SAMPLE_SIZE);
        if enc.is_ascii_compatible() && has_binary_markers(&after_bom[..sniff_len]) {
            return Ok(vec![]);
        }

        let display = path.to_string_lossy();
        if enc == UTF_8 && !self.matcher.needs_whole_file() {
            return self.scan_utf8_stream(&mut file, bom_len, &mut eof, &display, limit, budget);
        }

        if !eof {
            read_remaining(&mut file, &mut self.buffer, MAX_FILE_SIZE as usize, budget)?;
            if budget.is_stopped() {
                return Ok(vec![]);
            }
        }

        let raw = &self.buffer[bom_len..];
        if enc == UTF_8 {
            if memchr(0, raw).is_some() {
                return Ok(vec![]);
            }
            let Ok(text) = std::str::from_utf8(raw) else {
                return Ok(vec![]);
            };
            return scan_whole_text(&self.matcher, text, &display, None, limit, budget);
        }

        if !decode_strict(enc, raw, &mut self.decoded, budget) {
            return Ok(vec![]);
        }
        let Ok(text) = std::str::from_utf8(&self.decoded) else {
            return Ok(vec![]);
        };
        if self.matcher.needs_whole_file() {
            scan_whole_text(&self.matcher, text, &display, None, limit, budget)
        } else {
            let mut matches = Vec::new();
            scan_single_line_chunk(
                &self.matcher,
                text,
                1,
                true,
                &display,
                None,
                limit,
                &mut matches,
            )?;
            Ok(matches)
        }
    }

    fn scan_utf8_stream(
        &mut self,
        file: &mut File,
        bom_len: usize,
        eof: &mut bool,
        display: &str,
        limit: usize,
        budget: &Budget,
    ) -> Result<Vec<SearchMatch>> {
        // Common fast path: files <= 256 KiB are already completely in memory.
        if *eof {
            let data = &self.buffer[bom_len..];
            if memchr(0, data).is_some() {
                return Ok(vec![]);
            }
            let Ok(text) = std::str::from_utf8(data) else {
                return Ok(vec![]);
            };
            let mut matches = Vec::new();
            scan_single_line_chunk(
                &self.matcher,
                text,
                1,
                true,
                display,
                None,
                limit,
                &mut matches,
            )?;
            return Ok(matches);
        }

        let mut start = bom_len;
        let mut scanned = bom_len;
        let mut line_num = 1_usize;
        let mut skipping_long_line = false;
        let mut matches = Vec::new();

        loop {
            if budget.is_stopped() {
                return Ok(vec![]);
            }
            if memchr(0, &self.buffer[scanned..]).is_some() {
                return Ok(vec![]);
            }
            if skipping_long_line {
                if let Some(at) = memchr(b'\n', &self.buffer[scanned..]) {
                    let nl = scanned + at;
                    if std::str::from_utf8(&self.buffer[..=nl]).is_err() {
                        return Ok(vec![]);
                    }
                    line_num += 1;
                    skipping_long_line = false;
                    self.buffer.drain(..=nl);
                    start = 0;
                    scanned = 0;
                    if *eof && self.buffer.is_empty() {
                        return Ok(matches);
                    }
                    if self.buffer.is_empty() {
                        let read = read_fill(file, &mut self.buffer, CHUNK_SIZE)?;
                        if read < CHUNK_SIZE {
                            *eof = true;
                        }
                    }
                    continue;
                }
                if *eof {
                    if std::str::from_utf8(&self.buffer).is_err() {
                        return Ok(vec![]);
                    }
                    return Ok(matches);
                }
                let Some(valid_end) = utf8_valid_prefix_len(&self.buffer) else {
                    return Ok(vec![]);
                };
                self.buffer.drain(..valid_end);
                scanned = self.buffer.len();
                let read = read_fill(file, &mut self.buffer, CHUNK_SIZE)?;
                if read < CHUNK_SIZE {
                    *eof = true;
                }
                continue;
            }

            let data = &self.buffer[start..];
            let end = if *eof {
                data.len()
            } else if let Some(at) = memrchr(b'\n', &self.buffer[scanned..]) {
                scanned - start + at + 1
            } else if data.len() >= LONG_LINE_CAP {
                // Avoid buffering multi-megabyte minified lines in memory: scan the
                // visible prefix once, then fast-forward to the next newline while
                // still checking for NUL bytes and invalid UTF-8 across chunks.
                let Some(cut) = utf8_valid_prefix_len(&data[..LONG_LINE_CAP]) else {
                    return Ok(vec![]);
                };
                if matches.len() < limit {
                    let text = std::str::from_utf8(&data[..cut]).expect("validated UTF-8 prefix");
                    let _ = scan_single_line_chunk(
                        &self.matcher,
                        text,
                        line_num,
                        true,
                        display,
                        None,
                        limit,
                        &mut matches,
                    )?;
                }
                self.buffer.drain(..start + cut);
                start = 0;
                scanned = 0;
                skipping_long_line = true;
                continue;
            } else {
                scanned = self.buffer.len();
                let room = (MAX_FILE_SIZE as usize).saturating_sub(self.buffer.len());
                if room == 0 {
                    return Ok(vec![]);
                }
                let want = CHUNK_SIZE.min(room);
                let read = read_fill(file, &mut self.buffer, want)?;
                if read < want {
                    *eof = true;
                }
                continue;
            };

            let slice = &data[..end];
            let Ok(text) = std::str::from_utf8(slice) else {
                return Ok(vec![]);
            };
            if matches.len() < limit {
                line_num = scan_single_line_chunk(
                    &self.matcher,
                    text,
                    line_num,
                    *eof,
                    display,
                    None,
                    limit,
                    &mut matches,
                )?;
            }
            if *eof {
                return Ok(matches);
            }

            self.buffer.drain(..start + end);
            start = 0;
            scanned = self.buffer.len();
            let read = read_fill(file, &mut self.buffer, CHUNK_SIZE)?;
            if read < CHUNK_SIZE {
                *eof = true;
            }
        }
    }
}

fn read_fill(file: &mut File, buffer: &mut Vec<u8>, want: usize) -> io::Result<usize> {
    if want == 0 {
        return Ok(0);
    }
    let start_len = buffer.len();
    buffer.resize(start_len + want, 0);
    let mut total = 0;
    while total < want {
        match file.read(&mut buffer[start_len + total..start_len + want]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                buffer.truncate(start_len);
                return Err(error);
            }
        }
    }
    buffer.truncate(start_len + total);
    Ok(total)
}

fn read_remaining(
    file: &mut File,
    buffer: &mut Vec<u8>,
    max_len: usize,
    budget: &Budget,
) -> io::Result<()> {
    while buffer.len() < max_len && !budget.is_stopped() {
        let want = CHUNK_SIZE.min(max_len - buffer.len());
        let read = read_fill(file, buffer, want)?;
        if read < want {
            break;
        }
    }
    Ok(())
}

fn decode_strict(
    encoding: &'static Encoding,
    raw: &[u8],
    out: &mut Vec<u8>,
    budget: &Budget,
) -> bool {
    out.clear();
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut offset = 0;
    let mut scratch = [0_u8; BINARY_SAMPLE_SIZE];
    loop {
        if budget.is_stopped() {
            return false;
        }
        let end = (offset + CHUNK_SIZE).min(raw.len());
        let last = end == raw.len();
        let mut chunk = &raw[offset..end];
        loop {
            let (result, read, written) =
                decoder.decode_to_utf8_without_replacement(chunk, &mut scratch, last);
            if matches!(result, DecoderResult::Malformed(..))
                || memchr(0, &scratch[..written]).is_some()
            {
                return false;
            }
            out.extend_from_slice(&scratch[..written]);
            chunk = &chunk[read..];
            match result {
                DecoderResult::InputEmpty => break,
                DecoderResult::OutputFull => continue,
                DecoderResult::Malformed(..) => return false,
            }
        }
        if last {
            return true;
        }
        offset = end;
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_single_line_chunk(
    matcher: &Matcher,
    text: &str,
    mut line_num: usize,
    eof: bool,
    display: &str,
    mirror: Option<&Mirror>,
    limit: usize,
    out: &mut Vec<SearchMatch>,
) -> Result<usize> {
    let bytes = text.as_bytes();
    let mut pos = 0;

    if matcher.can_block_find() {
        while pos < bytes.len() && out.len() < limit {
            let Some(at) = matcher.block_find(text, pos) else {
                break;
            };
            if at == bytes.len() && !eof {
                break;
            }
            let line_start = memrchr(b'\n', &bytes[pos..at]).map_or(pos, |i| pos + i + 1);
            let line_end =
                memchr(b'\n', &bytes[line_start..]).map_or(bytes.len(), |i| line_start + i);
            line_num += memchr_iter(b'\n', &bytes[pos..line_start]).count();
            collect_line_matches(
                matcher,
                &text[line_start..line_end],
                line_num,
                display,
                mirror,
                limit,
                out,
            )?;
            line_num += 1;
            if line_end >= bytes.len() {
                pos = bytes.len();
                break;
            }
            pos = line_end + 1;
        }
        if pos < bytes.len() {
            line_num += memchr_iter(b'\n', &bytes[pos..]).count();
        }
        return Ok(line_num);
    }

    // Fallback line-by-line scan if a single-line matcher has no block prefilter.
    for end in memchr_iter(b'\n', bytes) {
        if out.len() >= limit {
            break;
        }
        collect_line_matches(
            matcher,
            &text[pos..end],
            line_num,
            display,
            mirror,
            limit,
            out,
        )?;
        line_num += 1;
        pos = end + 1;
    }
    if eof && pos < bytes.len() && out.len() < limit {
        collect_line_matches(matcher, &text[pos..], line_num, display, mirror, limit, out)?;
        line_num += 1;
    }
    Ok(line_num)
}

fn collect_line_matches(
    matcher: &Matcher,
    line: &str,
    line_num: usize,
    display: &str,
    mirror: Option<&Mirror>,
    limit: usize,
    out: &mut Vec<SearchMatch>,
) -> Result<()> {
    let mut preview: Option<String> = None;
    let mut byte_cursor = 0;
    let mut col_cursor = 1_usize;

    let _ = matcher.find_all(line, |start, end| {
        if out.len() >= limit {
            return ControlFlow::Break(());
        }
        if start < byte_cursor {
            byte_cursor = 0;
            col_cursor = 1;
        }
        col_cursor += utf16_len(&line[byte_cursor..start]);
        let start_col = col_cursor;
        col_cursor += utf16_len(&line[start..end]);
        let end_col = col_cursor;
        byte_cursor = end;

        let line_preview = preview.get_or_insert_with(|| build_preview(line)).clone();
        out.push(SearchMatch {
            path: display.into(),
            document_id: mirror.map(|m| m.id.clone()),
            version: mirror.map(|m| m.version),
            line: line_num,
            column: start_col,
            end_line: line_num,
            end_column: end_col,
            preview: line_preview,
            matched: line[start..end].into(),
        });
        if out.len() >= limit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })?;
    Ok(())
}

fn scan_whole_text(
    matcher: &Matcher,
    text: &str,
    display: &str,
    mirror: Option<&Mirror>,
    limit: usize,
    budget: &Budget,
) -> Result<Vec<SearchMatch>> {
    if !matcher.prefilter_accepts(text) {
        return Ok(vec![]);
    }
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let (mut offset, mut line, mut column) = (0_usize, 1_usize, 1_usize);
    let mut advance = |target: usize| -> (usize, usize) {
        let mut target = target.min(text.len());
        while !text.is_char_boundary(target) {
            target -= 1;
        }
        if target < offset {
            (offset, line, column) = (0, 1, 1);
        }
        let slice = &text[offset..target];
        if let Some(last_nl) = memrchr(b'\n', slice.as_bytes()) {
            line += memchr_iter(b'\n', &slice.as_bytes()[..=last_nl]).count();
            column = 1 + utf16_len(&slice[last_nl + 1..]);
        } else {
            column += utf16_len(slice);
        }
        offset = target;
        (line, column)
    };

    let mut preview_line = None;
    let mut preview = String::new();
    let _ = matcher.find_all(text, |start, end| {
        if out.len() >= limit || budget.is_stopped() {
            return ControlFlow::Break(());
        }
        let (start_line, start_col) = advance(start);
        let (end_line, end_col) = advance(end);
        if preview_line != Some(start_line) {
            let mut boundary = start.min(text.len());
            while !text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            let line_start = memrchr(b'\n', &bytes[..boundary]).map_or(0, |i| i + 1);
            let line_end =
                memchr(b'\n', &bytes[line_start..]).map_or(bytes.len(), |i| line_start + i);
            preview = build_preview(&text[line_start..line_end]);
            preview_line = Some(start_line);
        }
        out.push(SearchMatch {
            path: display.into(),
            document_id: mirror.map(|m| m.id.clone()),
            version: mirror.map(|m| m.version),
            line: start_line,
            column: start_col,
            end_line,
            end_column: end_col,
            preview: preview.clone(),
            matched: text[start..end].into(),
        });
        if out.len() >= limit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })?;
    Ok(out)
}

fn utf8_valid_prefix_len(bytes: &[u8]) -> Option<usize> {
    match std::str::from_utf8(bytes) {
        Ok(_) => Some(bytes.len()),
        Err(error) if error.error_len().is_none() => Some(error.valid_up_to()),
        Err(_) => None,
    }
}

fn utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().map(char::len_utf16).sum()
    }
}

fn build_preview(line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.len() <= PREVIEW_MAX_CHARS {
        line.trim_end().to_owned()
    } else {
        line.chars()
            .take(PREVIEW_MAX_CHARS)
            .collect::<String>()
            .trim_end()
            .into()
    }
}
