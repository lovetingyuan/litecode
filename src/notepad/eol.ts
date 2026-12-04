import type {
  NotepadClipboardModel,
  NotepadClipboardRange,
  NotepadEol,
} from "../types/notepad";

export const DEFAULT_NOTEPAD_EOL: NotepadEol = "LF";

export const NOTEPAD_EOLS: readonly { id: NotepadEol; label: string }[] = [
  { id: "LF", label: "LF" },
  { id: "CRLF", label: "CRLF" },
];

export function detectNoteEol(text: string): NotepadEol {
  return text.includes("\r\n") ? "CRLF" : DEFAULT_NOTEPAD_EOL;
}

export function eolSequenceFromModel(eol: string): NotepadEol {
  return eol === "\r\n" ? "CRLF" : "LF";
}

export function toEolCharacters(eol: NotepadEol): "\n" | "\r\n" {
  return eol === "CRLF" ? "\r\n" : "\n";
}

function compareRanges(a: NotepadClipboardRange, b: NotepadClipboardRange): number {
  return a.startLineNumber !== b.startLineNumber
    ? a.startLineNumber - b.startLineNumber
    : a.startColumn - b.startColumn;
}

function isEmptyRange(range: NotepadClipboardRange): boolean {
  return range.startLineNumber === range.endLineNumber && range.startColumn === range.endColumn;
}

function readFullLine(model: NotepadClipboardModel, lineNumber: number, eol: string): string {
  return (
    model.getValueInRange({
      startLineNumber: lineNumber,
      startColumn: model.getLineMinColumn(lineNumber),
      endLineNumber: lineNumber,
      endColumn: model.getLineMaxColumn(lineNumber),
    }) + eol
  );
}

export function extractEditorClipboardText(
  model: NotepadClipboardModel,
  selections: readonly NotepadClipboardRange[],
  emptySelectionClipboard = true,
): string | null {
  if (selections.length === 0) {
    return null;
  }
  const sorted = [...selections].sort(compareRanges);
  const eol = model.getEOL();
  const parts: string[] = [];
  let prevEmptyLine = 0;

  for (const range of sorted) {
    if (!isEmptyRange(range)) {
      parts.push(model.getValueInRange(range));
      prevEmptyLine = range.startLineNumber;
      continue;
    }
    if (!emptySelectionClipboard || range.startLineNumber === prevEmptyLine) {
      continue;
    }
    parts.push(readFullLine(model, range.startLineNumber, eol));
    prevEmptyLine = range.startLineNumber;
  }

  if (parts.length === 0) {
    return null;
  }
  return parts.length === 1 ? parts[0] : parts.join(eol);
}
