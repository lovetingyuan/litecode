use crate::media::{BINARY_SAMPLE_SIZE, has_binary_markers};
use encoding_rs::{DecoderResult, Encoding, UTF_8};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Cursor, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) fn is_text(
    path: &Path,
    encoding: Option<&str>,
    cancelled: &AtomicBool,
) -> io::Result<bool> {
    if cancelled.load(Ordering::Acquire) {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut sample = Vec::with_capacity(BINARY_SAMPLE_SIZE);
    (&mut file)
        .take(BINARY_SAMPLE_SIZE as u64)
        .read_to_end(&mut sample)?;

    // ripgrep lets a BOM override the requested encoding unless it is `none`.
    let (encoding, bom_len) = match encoding {
        Some("none") => (UTF_8, 0),
        label => Encoding::for_bom(&sample).unwrap_or_else(|| {
            let encoding = label.and_then(|label| Encoding::for_label(label.as_bytes()));
            (encoding.unwrap_or(UTF_8), 0)
        }),
    };
    let sample = &sample[bom_len..];
    if encoding.is_ascii_compatible() && has_binary_markers(sample) {
        return Ok(false);
    }

    let mut input = Cursor::new(sample).chain(BufReader::new(file));
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut decoded = [0; BINARY_SAMPLE_SIZE];
    while !cancelled.load(Ordering::Acquire) {
        let chunk = input.fill_buf()?;
        let last = chunk.is_empty();
        let (result, read, written) =
            decoder.decode_to_utf8_without_replacement(chunk, &mut decoded, last);
        if matches!(result, DecoderResult::Malformed(..)) || decoded[..written].contains(&0) {
            return Ok(false);
        }
        if last && result == DecoderResult::InputEmpty {
            return Ok(true);
        }
        input.consume(read);
    }
    Ok(false)
}
