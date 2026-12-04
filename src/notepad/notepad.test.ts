import { describe, expect, it } from "vitest";
import type { NoteMeta, NotepadClipboardModel, NotepadSnapshot } from "../types/notepad";
import { computeTextStats, displayNoteName, parseTitleAndFormat, sortNotes } from "./formats";
import {
  canReorderNotes,
  closeTabFromList,
  isReorderNoOp,
  isSyntaxHighlightEnabled,
  moveIdInList,
  reconcileSnapshot,
  reorderNotesByIds,
  reorderTabList,
  syncTabsToNoteOrder,
} from "./state";
import { extractPastedImage, resolvePastedImageMeta } from "./pastedImage";
import { detectNoteEol, extractEditorClipboardText } from "./eol";

function makeNote(overrides: Partial<NoteMeta> & { id: string }): NoteMeta {
  return {
    title: "Note",
    format: "txt",
    pinned: false,
    createdAt: 1000,
    updatedAt: 1000,
    preview: "",
    revision: 1,
    ...overrides,
  };
}

describe("notepad formats and title parsing", () => {
  it("parses known text extensions and preserves dotted non-extension titles", () => {
    expect(parseTitleAndFormat("meeting.md", "txt")).toEqual({ title: "meeting", format: "md" });
    expect(parseTitleAndFormat("config.yml", "txt")).toEqual({ title: "config", format: "yaml" });
    expect(parseTitleAndFormat(".env.local", "txt")).toEqual({
      title: ".env.local",
      format: "env",
    });
    expect(parseTitleAndFormat("Release v1.2", "txt")).toEqual({
      title: "Release v1.2",
      format: "txt",
    });
    expect(parseTitleAndFormat("   ", "txt")).toBeNull();
  });

  it("formats display names without duplicating extensions", () => {
    expect(displayNoteName("Note 1", "txt")).toBe("Note 1.txt");
    expect(displayNoteName("Note 1.txt", "txt")).toBe("Note 1.txt");
    expect(displayNoteName(".env.production", "env")).toBe(".env.production");
  });

  it("computes lines, words, and characters accurately", () => {
    expect(computeTextStats("")).toEqual({ lines: 1, words: 0, chars: 0 });
    expect(computeTextStats("hello world\nsecond\tline")).toEqual({
      lines: 2,
      words: 4,
      chars: 23,
    });
  });

  it("keeps pinned notes above unpinned notes across sort orders", () => {
    const a = makeNote({ id: "a", title: "Zebra", pinned: true, updatedAt: 100 });
    const b = makeNote({ id: "b", title: "Alpha", pinned: false, updatedAt: 500 });
    const c = makeNote({ id: "c", title: "Beta", pinned: false, updatedAt: 200 });
    expect(sortNotes([b, c, a], "manual").map((n) => n.id)).toEqual(["a", "b", "c"]);
    expect(sortNotes([c, b, a], "manual").map((n) => n.id)).toEqual(["a", "c", "b"]);
    expect(sortNotes([b, c, a], "updated").map((n) => n.id)).toEqual(["a", "b", "c"]);
    expect(sortNotes([b, c, a], "title").map((n) => n.id)).toEqual(["a", "b", "c"]);
  });
  it("defaults syntax highlighting to enabled per note until explicitly disabled", () => {
    expect(isSyntaxHighlightEnabled({}, "n1")).toBe(true);
    expect(isSyntaxHighlightEnabled({ n1: false }, "n1")).toBe(false);
    expect(isSyntaxHighlightEnabled({ n1: false }, "n2")).toBe(true);
  });
});

describe("notepad global sync reconciliation and tab operations", () => {
  it("preserves local active tab during remote updates and prunes deleted notes", () => {
    const snapshot: NotepadSnapshot = {
      revision: 5,
      notes: [makeNote({ id: "n1" }), makeNote({ id: "n3" })],
      activeId: "n3",
      openTabs: ["n3"],
    };
    const reconciled = reconcileSnapshot(
      {
        openTabs: ["n1", "n2"],
        activeId: "n1",
        contents: { n1: "keep", n2: "deleted" },
        markdownPreview: { n1: true, n2: true },
        syntaxHighlight: { n1: false, n2: false, n3: true },
      },
      snapshot,
    );
    expect(reconciled.activeId).toBe("n1");
    expect(reconciled.openTabs).toEqual(["n1"]);
    expect(reconciled.contents).toEqual({ n1: "keep" });
    expect(reconciled.markdownPreview).toEqual({ n1: true });
    expect(reconciled.syntaxHighlight).toEqual({ n1: false });

    const adopted = reconcileSnapshot(
      { openTabs: [], activeId: null, contents: {}, markdownPreview: {}, syntaxHighlight: {} },
      snapshot,
      { adoptTabs: true },
    );
    expect(adopted.activeId).toBe("n3");
    expect(adopted.openTabs).toEqual(["n3"]);
  });

  it("closes tabs and selects neighbor without losing remaining tabs", () => {
    expect(closeTabFromList(["a", "b", "c"], "b", "b")).toEqual({
      openTabs: ["a", "c"],
      activeId: "c",
    });
    expect(closeTabFromList(["a", "b"], "b", "b")).toEqual({
      openTabs: ["a"],
      activeId: "a",
    });
    expect(closeTabFromList(["a"], "a", "a")).toEqual({
      openTabs: [],
      activeId: null,
    });
    expect(reorderTabList(["a", "b", "c"], "c", "a")).toEqual(["c", "a", "b"]);
  });

  it("reorders notes with before/after placement and syncs open tabs to follow note order", () => {
    expect(moveIdInList(["a", "b", "c", "d"], "d", "a", "before")).toEqual(["d", "a", "b", "c"]);
    expect(moveIdInList(["a", "b", "c", "d"], "a", "d", "after")).toEqual(["b", "c", "d", "a"]);
    expect(moveIdInList(["a", "b", "c", "d"], "a", "b", "after")).toEqual(["b", "a", "c", "d"]);
    expect(isReorderNoOp(["a", "b", "c"], "a", "b", "before")).toBe(true);
    expect(isReorderNoOp(["a", "b", "c"], "b", "a", "after")).toBe(true);
    expect(isReorderNoOp(["a", "b", "c"], "a", "b", "after")).toBe(false);

    expect(syncTabsToNoteOrder(["c", "a"], ["b", "a", "d", "c"])).toEqual(["a", "c"]);

    const notes = [
      makeNote({ id: "p1", pinned: true }),
      makeNote({ id: "n1", pinned: false }),
      makeNote({ id: "n2", pinned: false }),
    ];
    const byId = new Map(notes.map((n) => [n.id, n]));
    expect(canReorderNotes(byId, "n2", "n1")).toBe(true);
    expect(canReorderNotes(byId, "n1", "p1")).toBe(false);
    expect(reorderNotesByIds(notes, ["p1", "n2"]).map((n) => n.id)).toEqual(["p1", "n2", "n1"]);

    // Remote reorder updates local openTabs order while preserving which tabs are open locally.
    const reconciled = reconcileSnapshot(
      {
        openTabs: ["n1", "n2"],
        activeId: "n1",
        contents: {},
        markdownPreview: {},
        syntaxHighlight: {},
        sort: "manual",
      },
      {
        revision: 9,
        notes: [notes[0], notes[2], notes[1]],
        activeId: "p1",
        openTabs: ["p1", "n2", "n1"],
        sort: "manual",
      },
    );
    expect(reconciled.openTabs).toEqual(["n2", "n1"]);
    expect(reconciled.activeId).toBe("n1");
  });
});

describe("notepad pasted image extraction", () => {
  const fixedDate = new Date(2026, 11, 2, 23, 5, 9);

  it("extracts clipboard screenshot images and generates timestamped filenames", () => {
    const file = new File([new Uint8Array([137, 80, 78, 71])], "image.png", { type: "image/png" });
    const clipboard = {
      getData: () => "",
      items: [{ kind: "file", getAsFile: () => file }],
      files: [],
    };
    const extracted = extractPastedImage(clipboard, fixedDate);
    expect(extracted).not.toBeNull();
    expect(extracted?.extension).toBe("png");
    expect(extracted?.formatLabel).toBe("PNG");
    expect(extracted?.defaultFileName).toBe("pasted-image-20261202-230509.png");
    expect(extracted?.size).toBe(4);
  });

  it("keeps meaningful filenames, infers mime from extension, and ignores text+image payloads", () => {
    const file = new File([new Uint8Array([1, 2, 3])], "diagram.webp", { type: "" });
    const resolved = resolvePastedImageMeta(file, fixedDate);
    expect(resolved?.mimeType).toBe("image/webp");
    expect(resolved?.defaultFileName).toBe("diagram.webp");

    const textAndImageClipboard = {
      getData: (type: string) => (type === "text/plain" ? "A\tB" : ""),
      items: [{ kind: "file", getAsFile: () => file }],
      files: [file],
    };
    expect(extractPastedImage(textAndImageClipboard, fixedDate)).toBeNull();

    const emptyFile = new File([], "empty.png", { type: "image/png" });
    expect(resolvePastedImageMeta(emptyFile, fixedDate)).toBeNull();
  });
});

describe("notepad EOL detection and clipboard extraction", () => {
  function makeModel(lines: readonly string[], eol: "\n" | "\r\n"): NotepadClipboardModel {
    return {
      getEOL: () => eol,
      getLineMinColumn: () => 1,
      getLineMaxColumn: (line) => (lines[line - 1]?.length ?? 0) + 1,
      getValueInRange: (range) => {
        if (range.startLineNumber === range.endLineNumber) {
          return (lines[range.startLineNumber - 1] ?? "").slice(
            range.startColumn - 1,
            range.endColumn - 1,
          );
        }
        const slice: string[] = [];
        for (let line = range.startLineNumber; line <= range.endLineNumber; line++) {
          const text = lines[line - 1] ?? "";
          if (line === range.startLineNumber) {
            slice.push(text.slice(range.startColumn - 1));
          } else if (line === range.endLineNumber) {
            slice.push(text.slice(0, range.endColumn - 1));
          } else {
            slice.push(text);
          }
        }
        return slice.join(eol);
      },
    };
  }

  it("defaults empty and LF notes to LF and detects existing CRLF notes", () => {
    expect(detectNoteEol("")).toBe("LF");
    expect(detectNoteEol("single line")).toBe("LF");
    expect(detectNoteEol("a\nb")).toBe("LF");
    expect(detectNoteEol("a\r\nb")).toBe("CRLF");
  });

  it("extracts multi-line, multi-cursor, and empty-line selections using model LF", () => {
    const model = makeModel(["first", "second", "third"], "\n");
    expect(
      extractEditorClipboardText(model, [
        { startLineNumber: 1, startColumn: 1, endLineNumber: 2, endColumn: 7 },
      ]),
    ).toBe("first\nsecond");

    // Empty selection copies the full line with trailing model EOL when enabled.
    expect(
      extractEditorClipboardText(model, [
        { startLineNumber: 2, startColumn: 3, endLineNumber: 2, endColumn: 3 },
      ]),
    ).toBe("second\n");

    // Unsorted multi-cursor selections are ordered and joined with model EOL.
    expect(
      extractEditorClipboardText(model, [
        { startLineNumber: 3, startColumn: 1, endLineNumber: 3, endColumn: 6 },
        { startLineNumber: 1, startColumn: 1, endLineNumber: 1, endColumn: 6 },
      ]),
    ).toBe("first\nthird");
  });
});
