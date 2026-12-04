import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
const x = vi.hoisted(() => ({ call: vi.fn() }));
vi.mock("../core/bridge", () => ({
  call: x.call,
  channel: (fn: unknown) => fn,
  errorMessage: (e: any) => e.message,
}));
vi.mock("../editor/documents", () => ({
  checkpoint: vi.fn(),
  newDocument: vi.fn(),
  openPath: vi.fn(),
  models: new Map(),
  showDocument: vi.fn(),
  normalize: (s: string) => s,
  relative: (s: string) => s,
  patchDoc: vi.fn(),
  basename: (s: string) => s,
  editors: new Map(),
  patchMediaView: vi.fn(),
}));
vi.mock("../editor/monaco", () => ({
  monaco: {
    Range: class {
      constructor(
        public startLineNumber: number,
        public startColumn: number,
        public endLineNumber: number,
        public endColumn: number,
      ) {}
      getStartPosition() {
        return { column: this.startColumn };
      }
      getEndPosition() {
        return { column: this.endColumn };
      }
    },
    editor: {
      createModel: (text: string) => ({
        getValue: () => text.replace(/\r\n/g, "\n"),
        getVersionId: () => 1,
        isDisposed: () => false,
        getValueInRange: () => "a",
        getOffsetAt: (p: any) => p.column - 1,
        dispose: () => {},
      }),
    },
  },
}));
import {
  activateSearchTab,
  cancelSearch,
  closeSearchTab,
  createSearchTab,
  createSearchEditor,
  findInFolder,
  removeSearchMatches,
  replaceMatches,
  runSearch,
} from "../search/search";
import { checkpoint, newDocument } from "../editor/documents";
import {
  initialSearch,
  patchSearch,
  primarySearchId,
  searchSession,
  setApp,
  useApp,
} from "../store/store";
import { defaultQuery, type Doc, type SearchBatch, type SearchMatch } from "../types/types";

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  vi.stubGlobal("window", { dispatchEvent: vi.fn() });
  for (const { id } of useApp.getState().searchSessions) {
    cancelSearch(id);
  }
  setApp({
    root: null,
    docs: {},
    searchSessions: [initialSearch()],
    activeSearchId: primarySearchId,
    nextSearchNumber: 2,
    searchHistory: [],
  });
  vi.clearAllMocks();
  x.call.mockResolvedValue(undefined);
  vi.mocked(checkpoint).mockResolvedValue(undefined);
});
afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const hit: SearchMatch = {
  path: "a.txt",
  documentId: null,
  version: null,
  line: 1,
  column: 1,
  endLine: 1,
  endColumn: 2,
  matched: "a",
  preview: "a",
};
const query = (text: string) => ({ ...defaultQuery, text });

it("groups dense Search Editor results once per file and preserves hit order", async () => {
  const matches = Array.from({ length: 20_000 }, (_, i) => ({
    ...hit,
    line: i + 1,
    preview: `hit ${i + 1}`,
  }));
  matches.splice(1, 0, { ...hit, path: "b.txt", preview: "second file" });
  await createSearchEditor({ ...query("a"), context: 0 }, matches);
  const text = vi.mocked(newDocument).mock.calls[0][0]!;
  expect(text.split("\n")).toHaveLength(20_006);
  expect(text).toContain("a.txt:\n  1:1: hit 1\n  2:1: hit 2");
  expect(text).toContain("  20000:1: hit 20000\nb.txt:\n  1:1: second file");
  expect(matches[1].path).toBe("b.txt");
});
function request(index = 0) {
  return x.call.mock.calls.filter(([command]) => command === "search_start")[index][1] as {
    requestId: string;
    query: typeof defaultQuery;
    onBatch: (batch: SearchBatch) => void;
  };
}
function emit(job: ReturnType<typeof request>, patch: Partial<SearchBatch> = {}) {
  job.onBatch({
    requestId: job.requestId,
    sequence: 1,
    matches: [hit],
    done: true,
    cancelled: false,
    limited: false,
    errors: [],
    ...patch,
  });
}

const openedDocument: Doc = {
  id: "editor-a",
  path: "a.txt",
  name: "a.txt",
  language: "plaintext",
  version: 1,
  dirty: false,
  revision: null,
  encoding: "utf8",
  eol: "LF",
};

function updateEditor(doc: Doc, version = doc.version) {
  setApp((state) => ({
    docs: { ...state.docs, [doc.id]: { ...doc, version, dirty: version > 1 } },
  }));
}

describe("Search refresh after edits", () => {
  it("updates unsaved matches after completion, including when a new file matches an empty result", async () => {
    const options = { ...query("a"), caseSensitive: true, include: "*.txt" };
    await runSearch(options);
    emit(request());
    updateEditor(openedDocument);
    updateEditor(openedDocument, 2);
    await vi.advanceTimersByTimeAsync(500);
    expect(request(1).query).toBe(options);
    expect(checkpoint).toHaveBeenLastCalledWith({ waitForMoves: true, persist: false });
    emit(request(1), { done: false, matches: [] });
    expect(searchSession()?.results).toEqual([hit]);
    emit(request(1), { sequence: 2, matches: [] });
    expect(searchSession()?.results).toEqual([]);

    const other = { ...openedDocument, id: "editor-b", path: "b.txt", name: "b.txt" };
    updateEditor(other);
    updateEditor(other, 2);
    await vi.advanceTimersByTimeAsync(500);
    const newHit = { ...hit, path: "b.txt", documentId: other.id, version: 2, line: 3, endLine: 3 };
    emit(request(2), { matches: [newHit] });
    expect(searchSession()?.results).toEqual([newHit]);
  });

  it("debounces edits and ignores an in-flight refresh after another edit or clear", async () => {
    await runSearch(query("a"));
    emit(request());
    updateEditor(openedDocument);
    updateEditor(openedDocument, 2);
    await vi.advanceTimersByTimeAsync(250);
    updateEditor(openedDocument, 3);
    await vi.advanceTimersByTimeAsync(300);
    expect(x.call.mock.calls.filter(([command]) => command === "search_start")).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(200);

    updateEditor(openedDocument, 4);
    await vi.advanceTimersByTimeAsync(500);
    expect(x.call.mock.calls.filter(([command]) => command === "search_start")).toHaveLength(2);
    emit(request(1), { matches: [] });
    expect(searchSession()?.results).toEqual([hit]);
    await vi.advanceTimersByTimeAsync(1);
    const latest = request(2);
    cancelSearch();
    patchSearch(primarySearchId, { results: [] });
    emit(latest);
    updateEditor(openedDocument, 5);
    await vi.advanceTimersByTimeAsync(500);
    expect(searchSession()?.results).toEqual([]);
    expect(x.call.mock.calls.filter(([command]) => command === "search_start")).toHaveLength(3);
  });

  it("refreshes an inactive tab on activation and preserves history and removed matches", async () => {
    const removed = { ...hit, path: "other.txt" };
    await runSearch(query("primary"));
    emit(request(), { matches: [hit, removed] });
    removeSearchMatches(primarySearchId, [removed]);
    const other = createSearchTab();
    await runSearch(query("secondary"), other);
    emit(request(1));
    activateSearchTab(primarySearchId);
    updateEditor(openedDocument);
    updateEditor(openedDocument, 2);
    await vi.advanceTimersByTimeAsync(500);
    emit(request(2), { matches: [{ ...removed }, hit] });
    expect(searchSession(primarySearchId)?.results).toEqual([hit]);
    expect(x.call.mock.calls.filter(([command]) => command === "search_start")).toHaveLength(3);

    activateSearchTab(other);
    await vi.advanceTimersByTimeAsync(1);
    expect(request(3).query.text).toBe("secondary");
    emit(request(3), { matches: [] });
    expect(searchSession(other)?.results).toEqual([]);
    expect(useApp.getState().searchHistory).toEqual(["secondary", "primary"]);
  });
});

describe("Search sessions", () => {
  it.each([
    ["", ""],
    ["src/", "./src/**"],
    ["src/components/", "./src/components/**"],
    ["src/[a],{b}*/", "./src/[[]a[]][,][{]b[}][*]/**"],
    ["!important/", "./{!}important/**"],
    [" spaced folder/", "./[ ]spaced[ ]folder/**"],
    ["src\\components\\", "./src/components/**"],
    ["./src/", "./src/**"],
  ])("sets a literal directory scope for %j without starting an empty search", (path, include) => {
    setApp({ root: "C:/project" });
    findInFolder(path);
    expect(searchSession()?.query.include).toBe(include);
    expect(useApp.getState().sidebar).toBe("search");
    expect(x.call).not.toHaveBeenCalled();
  });

  it("reuses the active search and rejects old directory results while preserving options", async () => {
    setApp({ root: "C:/project" });
    await runSearch(query("primary"), primarySearchId);
    const primary = searchSession(primarySearchId);
    const second = createSearchTab();
    const options = { ...query("needle"), include: "old/**", exclude: "*.json", openOnly: true };
    await runSearch(options, second);
    const old = request(1);
    findInFolder("src/");
    await vi.waitFor(() =>
      expect(x.call.mock.calls.filter(([c]) => c === "search_start")).toHaveLength(3),
    );
    emit(old);
    expect(searchSession(second)?.results).toEqual([]);
    expect(searchSession(second)?.query).toEqual({ ...options, include: "./src/**" });
    expect(useApp.getState().activeSearchId).toBe(second);
    expect(useApp.getState().searchSessions).toHaveLength(2);
    expect(searchSession(primarySearchId)).toBe(primary);
    expect(x.call).toHaveBeenCalledWith("search_cancel", { requestId: old.requestId });
  });

  it("routes concurrent batches, errors and limits to their own session while sharing history", async () => {
    const second = createSearchTab();
    await runSearch(query("first"), primarySearchId);
    await runSearch(query("second"), second);
    activateSearchTab(primarySearchId);
    emit(request(1), {
      matches: [{ ...hit, path: "second.txt" }],
      limited: true,
      errors: ["warning"],
    });
    emit(request(0));
    expect(searchSession(primarySearchId)).toMatchObject({
      results: [hit],
      searching: false,
      limited: false,
      searchErrors: [],
    });
    expect(searchSession(second)).toMatchObject({
      results: [{ ...hit, path: "second.txt" }],
      searching: false,
      limited: true,
      searchErrors: ["warning"],
    });
    expect(useApp.getState().searchHistory).toEqual(["second", "first"]);
    expect(x.call.mock.calls.filter(([command]) => command === "search_ack")).toHaveLength(2);
  });

  it("ignores cancelled, replaced and closed requests without affecting other sessions", async () => {
    const second = createSearchTab();
    await runSearch(query("main"), primarySearchId);
    await runSearch(query("cancelled"), second);
    cancelSearch(second);
    emit(request(1));
    expect(searchSession(second)?.results).toEqual([]);
    expect(searchSession(primarySearchId)?.searching).toBe(true);
    await runSearch(query("old"), second);
    await runSearch(query("new"), second);
    emit(request(2));
    expect(searchSession(second)?.results).toEqual([]);
    closeSearchTab(second);
    emit(request(3));
    expect(searchSession(second)).toBeUndefined();
    emit(request(0));
    expect(searchSession(primarySearchId)?.results).toEqual([hit]);
  });

  it("does not start a closed search after its checkpoint resolves", async () => {
    let resolve!: () => void;
    vi.mocked(checkpoint).mockReturnValueOnce(
      new Promise<void>((done) => {
        resolve = done;
      }),
    );
    const second = createSearchTab();
    const pending = runSearch(query("pending"), second);
    closeSearchTab(second);
    resolve();
    await pending;
    expect(x.call.mock.calls.some(([command]) => command === "search_start")).toBe(false);
  });

  it("cancels again when a closed request finishes registering in Rust", async () => {
    let resolve!: () => void;
    x.call.mockImplementation((command) =>
      command === "search_start"
        ? new Promise<void>((done) => {
            resolve = done;
          })
        : Promise.resolve(),
    );
    const second = createSearchTab();
    const pending = runSearch(query("pending"), second);
    await vi.waitFor(() => expect(resolve).toBeTypeOf("function"));
    const requestId = request().requestId;
    closeSearchTab(second);
    resolve();
    await pending;
    expect(
      x.call.mock.calls.filter(
        ([command, args]) => command === "search_cancel" && args.requestId === requestId,
      ),
    ).toHaveLength(2);
    expect(useApp.getState().searchHistory).toEqual([]);
  });

  it("resets tabs on workspace change, retaining only the primary query and rejecting old batches", async () => {
    setApp({ root: "C:/old" });
    const second = createSearchTab();
    await runSearch({ ...query("primary"), include: "*.ts" }, primarySearchId);
    await runSearch(query("secondary"), second);
    emit(request(0), { done: false });
    setApp({ root: "C:/new" });
    emit(request(0));
    emit(request(1));
    expect(useApp.getState().searchSessions).toHaveLength(1);
    expect(useApp.getState().activeSearchId).toBe(primarySearchId);
    expect(searchSession(primarySearchId)).toMatchObject({
      query: { text: "primary", include: "*.ts" },
      results: [],
      requestId: null,
      searching: false,
    });
    expect(x.call.mock.calls.filter(([command]) => command === "search_start")).toHaveLength(2);
  });

  it("reports start failures only in the originating session and handles empty queries locally", async () => {
    const second = createSearchTab();
    x.call.mockImplementation(async (command) => {
      if (command === "search_start") {
        throw new Error("busy");
      }
    });
    await runSearch(query("secondary"), second);
    expect(searchSession(second)).toMatchObject({
      searching: false,
      requestId: null,
      searchErrors: ["busy"],
    });
    expect(searchSession(primarySearchId)?.searchErrors).toEqual([]);
    x.call.mockClear();
    await runSearch(defaultQuery, second);
    expect(searchSession(second)).toMatchObject({
      searching: false,
      requestId: null,
      searchErrors: [],
      results: [],
    });
    expect(x.call).not.toHaveBeenCalled();
  });
});
it("preserves original mixed line endings in the disk replacement journal", async () => {
  const original = "a\r\nb\nc\n";
  x.call.mockImplementation(async (command: string) => {
    if (command === "read_document") {
      return { text: original, encoding: "utf8", revision: "original-byte-hash" };
    }
    if (command === "replacement_plan") {
      return [{ line: 1, column: 1, endLine: 1, endColumn: 2, text: "x" }];
    }
    if (command === "replace_disk") {
      return { succeeded: ["mixed.txt"], failed: [], remaining: [], complete: true };
    }
  });
  await replaceMatches(
    [
      {
        path: "mixed.txt",
        documentId: null,
        version: null,
        line: 1,
        column: 1,
        endLine: 1,
        endColumn: 2,
        matched: "a",
        preview: "a",
      },
    ],
    "x",
    false,
    query("a"),
  );
  const write = x.call.mock.calls.find(([command]) => command === "replace_disk");
  expect(write?.[1].edits).toEqual([
    {
      path: "mixed.txt",
      before: original,
      after: "x\nb\nc\n",
      encoding: "utf8",
      revision: "original-byte-hash",
    },
  ]);
});
