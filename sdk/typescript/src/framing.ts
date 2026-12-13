/** NDJSON line framing over a byte stream. */

/**
 * Incremental newline-delimited JSON decoder.
 *
 * Sockets split frames anywhere — including in the middle of a multi-byte
 * UTF-8 sequence — so decoding per chunk with `toString("utf8")` corrupts
 * characters and breaks JSON parsing. Using a streaming `TextDecoder` keeps
 * trailing UTF-8 bytes across chunks, works in both Node and browsers, and
 * scans lines in O(N) time without repeated prefix slicing.
 */
export class NdjsonDecoder {
  private buffer = "";
  private readonly utf8 = new TextDecoder("utf-8");

  push(chunk: Uint8Array | Buffer | string): unknown[] {
    this.buffer +=
      typeof chunk === "string"
        ? chunk
        : this.utf8.decode(chunk, { stream: true });
    const out: unknown[] = [];
    let start = 0;
    try {
      while (true) {
        const index = this.buffer.indexOf("\n", start);
        if (index === -1) break;
        const line = this.buffer.slice(start, index).trim();
        start = index + 1;
        if (line !== "") out.push(JSON.parse(line));
      }
    } finally {
      if (start > 0) {
        this.buffer = this.buffer.slice(start);
      }
    }
    return out;
  }
}

export function encodeFrame(frame: unknown): string {
  return `${JSON.stringify(frame)}\n`;
}
