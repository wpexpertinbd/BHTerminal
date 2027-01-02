// What a terminal SHOWS, as plain text — one line per line the program wrote.
//
// ⚠️ Read this, never the raw output, to recognise something ssh said. The raw
// stream is not text on Windows: its console re-sends the last character of a
// row to make the terminal wrap ("127.0" + cursor move + "0.0.1"), older ones
// re-draw whole screens, and both depend on the pane's size. The terminal has
// already worked all of that out.

/** The part of xterm.js' buffer this needs. */
export interface ScreenBuffer {
  readonly length: number;
  getLine(y: number): { readonly isWrapped: boolean; translateToString(trimRight?: boolean): string } | undefined;
}

export function screenText(buffer: ScreenBuffer): string {
  const lines: string[] = [];
  for (let y = 0; y < buffer.length; y++) {
    const row = buffer.getLine(y);
    if (!row) continue;
    // A blank on the edge of a wrapped row is part of the sentence; blanks
    // after the end of a line are only the empty rest of the row.
    const goesOn = buffer.getLine(y + 1)?.isWrapped ?? false;
    const text = row.translateToString(!goesOn);
    if (row.isWrapped && lines.length > 0) lines[lines.length - 1] += text;
    else lines.push(text);
  }
  return lines.join("\n");
}
