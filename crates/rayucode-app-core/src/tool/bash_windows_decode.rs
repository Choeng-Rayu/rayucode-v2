use std::mem;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, ReadBuf};

const MAX_PENDING_BYTES_BEFORE_SINGLE_BYTE: usize = 8 * 1024;

enum LineSearch {
    Found(usize),
    NeedMore,
}

enum Encoding {
    Utf16,
    SingleByte,
    NeedMore(usize),
}

/// Decode bytes produced by a Windows `cmd.exe` invocation into exact UTF-8.
///
/// `cmd /u` emits UTF-16LE for built-ins while external programs keep their own
/// encoding (UTF-8 or the active legacy console/OEM code page). Partial output
/// is forwarded as soon as it can be decoded; line endings are never rewritten
/// and invalid UTF-8 never stops draining.
struct WindowsStreamDecoder {
    pending: Vec<u8>,
    scan: usize,
    utf16: Option<bool>,
}

impl WindowsStreamDecoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            scan: 0,
            utf16: None,
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            if self.pending.is_empty() {
                break;
            }
            if self.utf16.is_none() {
                match detect_encoding(&self.pending, self.scan) {
                    Encoding::Utf16 => {
                        self.utf16 = Some(true);
                        self.scan = 0;
                    }
                    Encoding::SingleByte => {
                        self.utf16 = Some(false);
                        self.scan = 0;
                    }
                    Encoding::NeedMore(next_scan) => {
                        self.scan = next_scan;
                        if line_looks_utf16(&self.pending) {
                            self.utf16 = Some(true);
                            self.scan = 0;
                        } else if (self.pending.len() >= 2
                            && can_stream_single_byte_text(&self.pending))
                            || self.pending.len() >= MAX_PENDING_BYTES_BEFORE_SINGLE_BYTE
                        {
                            self.utf16 = Some(false);
                            self.scan = 0;
                        } else {
                            break;
                        }
                    }
                }
            }
            let before = self.pending.len();
            let line_end = if self.utf16 == Some(true) {
                self.take_utf16_stream(&mut out)
            } else {
                self.take_single_byte_stream(&mut out)
            };
            if line_end {
                self.utf16 = None;
                self.scan = 0;
            }
            if self.pending.len() >= before {
                break;
            }
        }
        out
    }

    fn take_utf16_stream(&mut self, out: &mut Vec<u8>) -> bool {
        let has_bom = self.pending.starts_with(&[0xFF, 0xFE]);
        let start = if has_bom { 2 } else { 0 };
        if let LineSearch::Found(end) = find_utf16_line_end(&self.pending, start) {
            out.extend_from_slice(decode_utf16_bytes(&self.pending[..end]).as_bytes());
            self.pending.drain(..end);
            return true;
        }
        let mut usable = start + ((self.pending.len() - start) / 2) * 2;
        if usable >= start + 2 {
            let last = u16::from_le_bytes([self.pending[usable - 2], self.pending[usable - 1]]);
            if (0xD800..=0xDBFF).contains(&last) {
                usable -= 2;
            }
        }
        let end = if usable > start {
            usable
        } else if has_bom && self.pending.len() >= 2 {
            start
        } else {
            0
        };
        if end > 0 {
            out.extend_from_slice(decode_utf16_bytes(&self.pending[..end]).as_bytes());
            self.pending.drain(..end);
        }
        false
    }

    fn take_single_byte_stream(&mut self, out: &mut Vec<u8>) -> bool {
        if let LineSearch::Found(end) = find_single_byte_line_end(&self.pending, 0) {
            out.extend_from_slice(decode_single_byte_bytes(&self.pending[..end]).as_bytes());
            self.pending.drain(..end);
            return true;
        }
        match std::str::from_utf8(&self.pending) {
            Ok(text) => {
                out.extend_from_slice(text.as_bytes());
                self.pending.clear();
            }
            Err(error) => {
                let valid = error.valid_up_to();
                if valid > 0 {
                    out.extend_from_slice(&self.pending[..valid]);
                    self.pending.drain(..valid);
                }
                if error.error_len().is_some() {
                    let text = decode_legacy_bytes(&self.pending)
                        .unwrap_or_else(|| String::from_utf8_lossy(&self.pending).into_owned());
                    out.extend_from_slice(text.as_bytes());
                    self.pending.clear();
                }
            }
        }
        false
    }

    fn finish(&mut self) -> Vec<u8> {
        if self.pending.is_empty() {
            self.utf16 = None;
            self.scan = 0;
            return Vec::new();
        }
        let raw = mem::take(&mut self.pending);
        self.scan = 0;
        let utf16 = self
            .utf16
            .take()
            .unwrap_or_else(|| looks_utf16_pending(&raw));
        if utf16 {
            decode_utf16_bytes(&raw).into_bytes()
        } else {
            decode_single_byte_bytes(&raw).into_bytes()
        }
    }
}

fn can_stream_single_byte_text(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|text| {
        text.chars()
            .all(|ch| !ch.is_control() || matches!(ch, '\t' | '\r' | '\n'))
    })
}

/// Decode a complete captured Windows command output blob (test helper).
#[cfg(test)]
pub(super) fn decode_windows_output(bytes: &[u8]) -> String {
    let mut decoder = WindowsStreamDecoder::new();
    let mut decoded = decoder.push(bytes);
    decoded.extend(decoder.finish());
    let text = String::from_utf8_lossy(&decoded);
    let mut output = String::new();
    for line in text.lines() {
        output.push_str(line);
        output.push('\n');
    }
    output
}

/// Thin test helper that collects decoded lines through the production stream
/// decoder so legacy line-oriented assertions exercise the same decoder.
#[cfg(test)]
struct WindowsTestLines {
    decoder: WindowsStreamDecoder,
    pending_line: Vec<u8>,
}

#[cfg(test)]
impl WindowsTestLines {
    fn new() -> Self {
        Self {
            decoder: WindowsStreamDecoder::new(),
            pending_line: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let decoded = self.decoder.push(bytes);
        self.split_lines(&decoded)
    }

    fn finish(&mut self) -> Vec<String> {
        let decoded = self.decoder.finish();
        let mut lines = self.split_lines(&decoded);
        if !self.pending_line.is_empty() {
            let raw = mem::take(&mut self.pending_line);
            lines.push(decode_test_line(&raw));
        }
        lines
    }

    fn split_lines(&mut self, decoded: &[u8]) -> Vec<String> {
        self.pending_line.extend_from_slice(decoded);
        let mut lines = Vec::new();
        while let Some(position) = self.pending_line.iter().position(|byte| *byte == b'\n') {
            let raw: Vec<u8> = self.pending_line.drain(..=position).collect();
            lines.push(decode_test_line(&raw));
        }
        lines
    }
}

#[cfg(test)]
fn decode_test_line(raw: &[u8]) -> String {
    let mut end = raw.len();
    if end > 0 && raw[end - 1] == b'\n' {
        end -= 1;
        if end > 0 && raw[end - 1] == b'\r' {
            end -= 1;
        }
    }
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// Async reader that turns a raw Windows command pipe into a UTF-8 byte stream.
///
/// Wrapping the child pipe before `BufReader`/`PreviewReader` keeps line
/// splitting, progress parsing, background file output, and exact bytes
/// identical across platforms while sharing one decoder.
pub(super) struct WindowsDecodingReader<R> {
    inner: R,
    decoder: WindowsStreamDecoder,
    out: Vec<u8>,
    out_pos: usize,
    eof: bool,
}

impl<R> WindowsDecodingReader<R> {
    pub(super) fn new(inner: R) -> Self {
        Self {
            inner,
            decoder: WindowsStreamDecoder::new(),
            out: Vec::new(),
            out_pos: 0,
            eof: false,
        }
    }

    fn queue_bytes(&mut self, bytes: Vec<u8>) {
        self.out.extend_from_slice(&bytes);
    }

    fn copy_out(&mut self, buf: &mut ReadBuf<'_>) {
        if self.out_pos >= self.out.len() {
            return;
        }
        let available = &self.out[self.out_pos..];
        let n = available.len().min(buf.remaining());
        buf.put_slice(&available[..n]);
        self.out_pos += n;
        if self.out_pos >= self.out.len() {
            self.out.clear();
            self.out_pos = 0;
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for WindowsDecodingReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let start = buf.filled().len();
        loop {
            this.copy_out(buf);
            if buf.filled().len() > start || buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            if this.eof {
                return Poll::Ready(Ok(()));
            }
            let mut chunk = [0u8; 8192];
            let mut read_buf = ReadBuf::new(&mut chunk);
            match Pin::new(&mut this.inner).poll_read(cx, &mut read_buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Ready(Ok(())) => {
                    let bytes = read_buf.filled();
                    if bytes.is_empty() {
                        this.eof = true;
                        let bytes = this.decoder.finish();
                        this.queue_bytes(bytes);
                    } else {
                        let bytes = this.decoder.push(bytes);
                        this.queue_bytes(bytes);
                    }
                }
            }
        }
    }
}

fn detect_encoding(bytes: &[u8], scan: usize) -> Encoding {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Encoding::Utf16;
    }
    let mut index = scan.min(bytes.len());
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            return classify_newline(bytes, index);
        }
        index += 1;
    }
    Encoding::NeedMore(bytes.len())
}

fn classify_newline(bytes: &[u8], index: usize) -> Encoding {
    let utf16_prefix = line_looks_utf16(&bytes[..index]);
    if index % 2 == 0 {
        if index + 1 >= bytes.len() {
            // A trailing LF in a UTF-16LE CRLF may have been split from its
            // high null byte; a single-byte CRLF is complete on its own.
            if utf16_prefix {
                return Encoding::NeedMore(index);
            }
            if index > 0 && bytes[index - 1] == b'\r' {
                return Encoding::SingleByte;
            }
            return Encoding::NeedMore(index);
        }
        if bytes[index + 1] == 0 {
            return Encoding::Utf16;
        }
        // A low byte of `0x0A` in UTF-16LE (e.g. U+xx0A scripts) is followed
        // by its non-zero high byte and then the aligned line terminator.
        // The aligned lookahead cannot match a later UTF-16 line after a
        // single-byte line ending at an even offset, because that next line
        // starts at an odd offset.
        if utf16_prefix || has_utf16_line_end(bytes, index + 2) {
            return Encoding::Utf16;
        }
        return Encoding::SingleByte;
    }
    // A high byte of `0x0A` in UTF-16LE (e.g. U+0Axx scripts) lands on an odd
    // offset and can look like a newline. ASCII CRLF ending here is complete
    // single-byte output when the line prefix has no UTF-16LE evidence.
    if utf16_prefix {
        return Encoding::Utf16;
    }
    if index > 0 && bytes[index - 1] == b'\r' {
        return Encoding::SingleByte;
    }
    if starts_with_utf16_terminator(bytes, index + 1) {
        return Encoding::Utf16;
    }
    Encoding::SingleByte
}

fn has_utf16_line_end(bytes: &[u8], from: usize) -> bool {
    matches!(find_utf16_line_end(bytes, from), LineSearch::Found(_))
}

fn starts_with_utf16_terminator(bytes: &[u8], start: usize) -> bool {
    let rest = &bytes[start.min(bytes.len())..];
    rest.starts_with(&[0x0D, 0x00, 0x0A, 0x00]) || rest.starts_with(&[0x0A, 0x00])
}

fn line_looks_utf16(prefix: &[u8]) -> bool {
    prefix.starts_with(&[0xFF, 0xFE])
        || prefix
            .iter()
            .enumerate()
            .skip(1)
            .step_by(2)
            .any(|(_, byte)| *byte == 0)
}

fn looks_utf16_pending(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xFE])
        || bytes.windows(3).any(|window| window == [0x0D, 0x00, 0x0A])
        || (bytes.len() % 2 == 0 && line_looks_utf16(bytes))
}

fn find_single_byte_line_end(bytes: &[u8], scan: usize) -> LineSearch {
    if let Some(offset) = bytes[scan.min(bytes.len())..]
        .iter()
        .position(|byte| *byte == b'\n')
    {
        LineSearch::Found(scan.min(bytes.len()) + offset + 1)
    } else {
        LineSearch::NeedMore
    }
}

fn find_utf16_line_end(bytes: &[u8], scan: usize) -> LineSearch {
    let mut index = scan & !1;
    while index + 1 < bytes.len() {
        if bytes[index] == b'\n' && bytes[index + 1] == 0 {
            return LineSearch::Found(index + 2);
        }
        index += 2;
    }
    LineSearch::NeedMore
}

fn decode_utf16_bytes(raw: &[u8]) -> String {
    let bytes = raw.strip_prefix(&[0xFF, 0xFE]).unwrap_or(raw);
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        units.push(u16::from_le_bytes([pair[0], pair[1]]));
    }
    let mut text = String::from_utf16_lossy(&units);
    if bytes.len() % 2 == 1 {
        text.push('\u{FFFD}');
    }
    text
}

fn decode_single_byte_bytes(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_string(),
        Err(_) => {
            decode_legacy_bytes(raw).unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
        }
    }
}

fn decode_legacy_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    for code_page in legacy_code_pages() {
        if let Some(text) = decode_with_code_page(bytes, code_page) {
            return Some(text);
        }
    }
    None
}

fn legacy_code_pages() -> Vec<u32> {
    use windows_sys::Win32::Globalization::{GetACP, GetOEMCP};
    use windows_sys::Win32::System::Console::GetConsoleOutputCP;

    let mut pages = Vec::new();
    let console = unsafe { GetConsoleOutputCP() };
    if is_legacy_code_page(console) {
        pages.push(console);
    }
    let oem = unsafe { GetOEMCP() };
    if is_legacy_code_page(oem) && !pages.contains(&oem) {
        pages.push(oem);
    }
    let ansi = unsafe { GetACP() };
    if is_legacy_code_page(ansi) && !pages.contains(&ansi) {
        pages.push(ansi);
    }
    pages
}

fn is_legacy_code_page(code_page: u32) -> bool {
    code_page != 0 && code_page != windows_sys::Win32::Globalization::CP_UTF8
}

fn decode_with_code_page(bytes: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;

    let byte_len = i32::try_from(bytes.len()).ok()?;
    let wide_len = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            byte_len,
            std::ptr::null_mut(),
            0,
        )
    };
    if wide_len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; wide_len as usize];
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            byte_len,
            wide.as_mut_ptr(),
            wide_len,
        )
    };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(String::from_utf16_lossy(&wide))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le(text: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn decodes_cmd_utf16le_bom_crlf_and_unicode() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(utf16le("你好 rayu\r\nsecond\r\n"));
        assert_eq!(decode_windows_output(&bytes), "你好 rayu\nsecond\n");
    }

    #[test]
    fn decodes_fragmented_utf16le_khmer_and_ascii_lines() {
        let text = "សួស្តី\r\nhello\r\nខ្មែរ\r\n";
        let bytes = utf16le(text);
        for chunk_size in [1, 2, 3, 5, 7] {
            let mut decoder = WindowsTestLines::new();
            let mut lines = Vec::new();
            for chunk in bytes.chunks(chunk_size) {
                lines.extend(decoder.push(chunk));
            }
            lines.extend(decoder.finish());
            assert_eq!(
                lines,
                vec!["សួស្តី".to_string(), "hello".to_string(), "ខ្មែរ".to_string()],
                "chunk size {chunk_size}"
            );
        }
    }

    #[test]
    fn utf16le_line_split_between_lf_and_high_null_stays_intact() {
        let full = utf16le("你好\r\nsecond\r\n");
        let split = full
            .iter()
            .position(|byte| *byte == b'\n')
            .expect("newline byte")
            + 1;
        let mut decoder = WindowsTestLines::new();
        let mut lines = decoder.push(&full[..split]);
        assert!(lines.is_empty());
        lines.extend(decoder.push(&full[split..]));
        lines.extend(decoder.finish());
        assert_eq!(lines, vec!["你好".to_string(), "second".to_string()]);
    }

    #[test]
    fn decodes_utf16le_character_whose_low_byte_is_lf() {
        let bytes = utf16le("上\r\nnext\r\n");
        assert_eq!(decode_windows_output(&bytes), "上\nnext\n");
    }

    #[test]
    fn decodes_utf16le_character_whose_high_byte_is_lf() {
        // U+0A05 has high byte 0x0A, which looks like a single-byte newline at
        // an odd offset; the aligned terminator later in the buffer must win.
        let bytes = utf16le("ਅ\r\nnext\r\n");
        assert_eq!(decode_windows_output(&bytes), "ਅ\nnext\n");
    }

    #[test]
    fn decodes_utf8_external_output_and_keeps_draining_after_invalid_bytes() {
        let mut decoder = WindowsTestLines::new();
        let lines = decoder.push(b"caf\xc3\xa9 utf8\r\nbad\xfflegacy\r\nafter\r\n");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "café utf8");
        assert!(lines[1].contains("legacy"));
        assert_eq!(lines[2], "after");
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn single_byte_crlf_at_buffer_end_emits_immediately() {
        let mut decoder = WindowsTestLines::new();
        assert_eq!(decoder.push(b"after\r\n"), vec!["after".to_string()]);
        assert_eq!(
            decoder.push(b"caf\xc3\xa9 utf8\r\n"),
            vec!["café utf8".to_string()]
        );
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn utf8_first_line_followed_by_utf16_lines_stays_single_byte() {
        let first_lines: [&[u8]; 3] = [b"native utf8\r\n", b"caf\xc3\xa9\r\n", b"\xc3\xa9\r\n"];
        let expected_first = ["native utf8", "café", "é"];
        for (first, expected_first) in first_lines.iter().zip(expected_first) {
            let mut bytes = first.to_vec();
            bytes.extend(utf16le("cmd builtin\r\n"));
            assert_eq!(
                decode_windows_output(&bytes),
                format!("{expected_first}\ncmd builtin\n")
            );
        }
    }

    #[test]
    fn legacy_code_page_fallback_decodes_oem_bytes() {
        assert_eq!(
            decode_with_code_page(b"caf\x82", 437).as_deref(),
            Some("café")
        );
    }

    #[test]
    fn mixed_cmd_utf16le_and_external_utf8_lines_decode_in_order() {
        let mut bytes = utf16le("before\r\n");
        bytes.extend_from_slice(b"native utf8\r\n");
        bytes.extend(utf16le("after\r\n"));
        assert_eq!(
            decode_windows_output(&bytes),
            "before\nnative utf8\nafter\n"
        );
    }

    #[test]
    fn single_byte_line_without_trailing_newline_flushes_on_finish() {
        let mut decoder = WindowsTestLines::new();
        assert!(decoder.push(b"tail").is_empty());
        assert_eq!(decoder.finish(), vec!["tail".to_string()]);
    }

    #[tokio::test]
    async fn decoding_reader_decodes_fragmented_mixed_utf16le_and_utf8_lines() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut raw = utf16le("សួស្តី\r\n");
        raw.extend_from_slice(b"native utf8\r\n");
        raw.extend(utf16le("ខ្មែរ\r\n"));
        let (mut writer, reader) = tokio::io::duplex(1);
        let writer_task = tokio::spawn(async move {
            for chunk in raw.chunks(1) {
                writer.write_all(chunk).await.unwrap();
            }
        });
        let mut reader = WindowsDecodingReader::new(reader);
        let mut output = String::new();
        reader.read_to_string(&mut output).await.unwrap();
        writer_task.await.unwrap();
        assert_eq!(output, "សួស្តី\r\nnative utf8\r\nខ្មែរ\r\n");
    }

    #[tokio::test]
    async fn decoding_reader_decodes_fragmented_utf16le_and_invalid_utf8() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut raw = utf16le("សួស្តី\r\n");
        raw.extend_from_slice(b"utf8 caf\xc3\xa9\r\nbad\xffline\r\n");
        let (mut writer, reader) = tokio::io::duplex(1);
        let writer_task = tokio::spawn(async move {
            for chunk in raw.chunks(1) {
                writer.write_all(chunk).await.unwrap();
            }
        });
        let mut reader = WindowsDecodingReader::new(reader);
        let mut output = String::new();
        reader.read_to_string(&mut output).await.unwrap();
        writer_task.await.unwrap();

        let lines = output.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "សួស្តី");
        assert_eq!(lines[1], "utf8 café");
        assert!(lines[2].starts_with("bad") && lines[2].ends_with("line"));
    }

    #[tokio::test]
    async fn decoding_reader_streams_partial_output_without_newline_or_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (mut writer, pipe) = tokio::io::duplex(64);
        let mut reader = WindowsDecodingReader::new(pipe);
        writer.write_all(b"partial").await.unwrap();

        let mut output = Vec::new();
        let mut buf = [0u8; 4];
        while output.len() < b"partial".len() {
            let n = tokio::time::timeout(std::time::Duration::from_secs(1), reader.read(&mut buf))
                .await
                .expect("partial output should arrive before newline or EOF")
                .unwrap();
            assert!(n > 0);
            output.extend_from_slice(&buf[..n]);
        }
        assert_eq!(output, b"partial");

        drop(writer);
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).await.unwrap();
        assert!(
            tail.is_empty(),
            "reader synthesized trailing bytes: {tail:?}"
        );
    }

    #[tokio::test]
    async fn decoding_reader_preserves_crlf_cr_and_partial_tail() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let raw = b"one\r\ntwo\rthree";
        let (mut writer, pipe) = tokio::io::duplex(64);
        let mut reader = WindowsDecodingReader::new(pipe);
        writer.write_all(raw).await.unwrap();
        drop(writer);

        let mut output = String::new();
        reader.read_to_string(&mut output).await.unwrap();
        assert_eq!(output.as_bytes(), raw);
    }

    #[tokio::test]
    async fn decoding_reader_preserves_utf16le_crlf_and_partial_tail() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut raw = vec![0xFF, 0xFE];
        raw.extend(utf16le("one\r\ntwo"));
        let (mut writer, pipe) = tokio::io::duplex(64);
        let writer_task = tokio::spawn(async move {
            writer.write_all(&raw).await.unwrap();
        });
        let mut reader = WindowsDecodingReader::new(pipe);
        let mut output = String::new();
        reader.read_to_string(&mut output).await.unwrap();
        writer_task.await.unwrap();
        assert_eq!(output, "one\r\ntwo");
    }

    #[tokio::test]
    async fn decoding_reader_handles_fragmented_utf16le_ascii_without_newline() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let raw = utf16le("hi");
        let (mut writer, pipe) = tokio::io::duplex(1);
        let writer_task = tokio::spawn(async move {
            for chunk in raw.chunks(1) {
                writer.write_all(chunk).await.unwrap();
            }
        });
        let mut reader = WindowsDecodingReader::new(pipe);
        let mut output = String::new();
        reader.read_to_string(&mut output).await.unwrap();
        writer_task.await.unwrap();
        assert_eq!(output, "hi");
    }

    #[tokio::test]
    async fn decoding_reader_preserves_bytes_across_small_read_buffers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let raw = format!("head\r\n{}\r\ntail", "y".repeat(9_000));
        let expected = raw.clone();
        let (mut writer, pipe) = tokio::io::duplex(256);
        let writer_task = tokio::spawn(async move {
            writer.write_all(raw.as_bytes()).await.unwrap();
        });
        let mut reader = WindowsDecodingReader::new(pipe);
        let mut output = Vec::new();
        let mut buf = [0u8; 7];
        loop {
            let n = reader.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            output.extend_from_slice(&buf[..n]);
        }
        writer_task.await.unwrap();
        assert_eq!(output, expected.as_bytes());
    }

    #[tokio::test]
    async fn decoding_reader_streams_invalid_legacy_bytes_without_newline_or_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let raw = vec![0xFF; MAX_PENDING_BYTES_BEFORE_SINGLE_BYTE];
        let (mut writer, pipe) = tokio::io::duplex(MAX_PENDING_BYTES_BEFORE_SINGLE_BYTE * 2);
        let mut reader = WindowsDecodingReader::new(pipe);
        writer.write_all(&raw).await.unwrap();

        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(std::time::Duration::from_secs(1), reader.read(&mut buf))
            .await
            .expect("legacy output should stream without waiting for newline or EOF")
            .unwrap();
        assert!(n > 0);
        assert!(
            reader.decoder.pending.len() < MAX_PENDING_BYTES_BEFORE_SINGLE_BYTE,
            "legacy bytes must not accumulate without bound"
        );

        drop(writer);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
    }
}
