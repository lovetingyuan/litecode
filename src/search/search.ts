import { call, channel, errorMessage } from "../core/bridge";
import {
  useApp,
  setApp,
  initialSearch,
  primarySearchId,
  searchSession,
  patchSearch,
} from "../store/store";
import {
  checkpoint,
  newDocument,
  openPath,
  models,
  showDocument,
  normalize,
  patchDoc,
} from "../editor/documents";
import type {
  Doc,
  SearchBatch,
  SearchMatch,
  DiskDocument,
  Query,
  SearchSession,
} from "../types/types";
import { isTextDocument } from "../utils/media";
import { cancelReplacementPlan } from "./replacements";

type LiveSearch = { query: Query; needsRefresh: boolean; dismissed: Set<string> };

const liveSearches = new Map<string, LiveSearch>();
const refreshDelay = 500;
let lastSearchEdit = 0;
let refreshTimer: ReturnType<typeof setTimeout> | undefined;

export function focusSearch(showDetails = false) {
  setTimeout(
    () => window.dispatchEvent(new CustomEvent("focus-search", { detail: showDetails })),
    0,
  );
}

export function folderSearchPattern(path: string) {
  // Character classes keep literal glob characters portable to Windows globset.
  const directory = path
    .replace(/\\/g, "/")
    .replace(/^\.\//, "")
    .replace(/\/$/, "")
    .replace(/[*?[\]{},\s]/g, "[$&]")
    .replace(/^!/, "{!}");
  if (!directory) {
    return "";
  }
  return /^(?:[a-z]:\/|\/)/i.test(directory) ? `${directory}/**` : `./${directory}/**`;
}

export function findInFolder(path: string) {
  const search = searchSession();
  if (!useApp.getState().root || !search) {
    return;
  }
  if (search.id === primarySearchId) {
    cancelReplacementPlan();
  }
  setApp({ sidebar: "search", view: "editor" });
  void runSearch({ ...search.query, include: folderSearchPattern(path) }, search.id);
  focusSearch(true);
}

export function activateSearchTab(id: string) {
  if (searchSession(id)) {
    setApp({ activeSearchId: id });
  }
}

export function createSearchTab() {
  const s = useApp.getState();
  const search = initialSearch(crypto.randomUUID(), s.nextSearchNumber);
  setApp({
    searchSessions: [...s.searchSessions, search],
    activeSearchId: search.id,
    nextSearchNumber: s.nextSearchNumber + 1,
    sidebar: "search",
    view: "editor",
  });
  focusSearch();
  return search.id;
}

export function closeSearchTab(id: string) {
  const s = useApp.getState();
  const index = s.searchSessions.findIndex((search) => search.id === id);
  if (id === primarySearchId || index < 0) {
    return;
  }
  cancelSearch(id);
  setApp({
    searchSessions: useApp.getState().searchSessions.filter((search) => search.id !== id),
    activeSearchId: s.activeSearchId === id ? s.searchSessions[index - 1].id : s.activeSearchId,
  });
  if (s.activeSearchId === id) {
    focusSearch();
  }
}

function resetSearchTabs() {
  const query = searchSession(primarySearchId)!.query;
  liveSearches.clear();
  for (const search of useApp.getState().searchSessions) {
    cancelSearch(search.id);
  }
  setApp({
    searchSessions: [{ ...initialSearch(), query: { ...query } }],
    activeSearchId: primarySearchId,
  });
}

function pendingRefresh() {
  const search = searchSession();
  const live = search && liveSearches.get(search.id);
  if (
    search &&
    live?.needsRefresh &&
    live.query === search.query &&
    !search.requestId &&
    !useApp.getState().replacementPhase
  ) {
    return { id: search.id, live };
  }
}

function scheduleRefresh() {
  clearTimeout(refreshTimer);
  if (pendingRefresh()) {
    refreshTimer = setTimeout(
      () => {
        const pending = pendingRefresh();
        if (pending) {
          pending.live.needsRefresh = false;
          void startSearch(pending.id, pending.live, true);
        }
      },
      Math.max(0, lastSearchEdit + refreshDelay - Date.now()),
    );
  }
}

function editedSearchDocuments(docs: Record<string, Doc>, previous: Record<string, Doc>) {
  return (
    Object.values(docs).some((doc) => {
      const before = previous[doc.id];
      return before && before.version !== doc.version && isTextDocument(doc);
    }) || Object.values(previous).some((doc) => !docs[doc.id] && doc.dirty && isTextDocument(doc))
  );
}

useApp.subscribe((state, previous) => {
  if (state.root !== previous.root) {
    resetSearchTabs();
    return;
  }
  if (
    liveSearches.size &&
    state.docs !== previous.docs &&
    editedSearchDocuments(state.docs, previous.docs)
  ) {
    lastSearchEdit = Date.now();
    for (const live of liveSearches.values()) {
      live.needsRefresh = true;
    }
    scheduleRefresh();
  } else if (
    state.activeSearchId !== previous.activeSearchId ||
    state.replacementPhase !== previous.replacementPhase
  ) {
    scheduleRefresh();
  }
});

export async function runSearch(query?: Query, id = useApp.getState().activeSearchId) {
  const search = searchSession(id);
  if (!search) {
    return;
  }
  query ??= search.query;
  cancelSearch(id);
  if (!query.text) {
    patchSearch(id, { query, results: [], limited: false, searchErrors: [] });
    return;
  }
  const live: LiveSearch = { query, needsRefresh: false, dismissed: new Set() };
  liveSearches.set(id, live);
  await startSearch(id, live);
}

function matchKey({ path, line, column, endLine, endColumn, matched }: SearchMatch) {
  return JSON.stringify([normalize(path), line, column, endLine, endColumn, matched]);
}

export function removeSearchMatches(id: string, matches: SearchMatch[]) {
  const search = searchSession(id);
  if (!search) {
    return;
  }
  const removed = new Set(matches);
  const dismissed = liveSearches.get(id)?.dismissed;
  for (const match of matches) {
    dismissed?.add(matchKey(match));
  }
  patchSearch(id, { results: search.results.filter((match) => !removed.has(match)) });
}

function createStreamPublisher(id: string, isCurrent: () => boolean) {
  const pendingMatches: SearchMatch[] = [];
  const pendingErrors: string[] = [];
  let pendingLimited = false;
  let publishedFirst = false;
  let cancelScheduled: (() => void) | null = null;

  const flush = (batch?: SearchBatch) => {
    cancelScheduled?.();
    cancelScheduled = null;
    if (!isCurrent()) {
      pendingMatches.length = 0;
      pendingErrors.length = 0;
      return;
    }
    const search = searchSession(id);
    if (!search) {
      return;
    }
    const hasPending = pendingMatches.length > 0 || pendingErrors.length > 0 || pendingLimited;
    const results = hasPending
      ? {
          results: pendingMatches.length
            ? search.results.concat(pendingMatches)
            : search.results,
          limited: search.limited || pendingLimited,
          searchErrors: pendingErrors.length
            ? search.searchErrors.concat(pendingErrors)
            : search.searchErrors,
        }
      : undefined;
    pendingMatches.length = 0;
    pendingErrors.length = 0;
    pendingLimited = false;
    if (results || batch?.done) {
      patchSearch(id, {
        ...results,
        searching: batch ? !batch.done : search.searching,
        requestId: batch?.done ? null : search.requestId,
      });
    }
  };

  return (batch: SearchBatch) => {
    if (batch.matches.length) {
      pendingMatches.push(...batch.matches);
    }
    if (batch.errors.length) {
      pendingErrors.push(...batch.errors);
    }
    if (batch.limited) {
      pendingLimited = true;
    }
    if (batch.done || !publishedFirst) {
      publishedFirst = true;
      flush(batch);
    } else if (!cancelScheduled) {
      if (typeof requestAnimationFrame === "function") {
        const handle = requestAnimationFrame(() => {
          cancelScheduled = null;
          flush();
        });
        cancelScheduled = () => cancelAnimationFrame(handle);
      } else {
        const handle = setTimeout(() => {
          cancelScheduled = null;
          flush();
        }, 16);
        cancelScheduled = () => clearTimeout(handle);
      }
    }
    void call("search_ack", { requestId: batch.requestId, sequence: batch.sequence });
    if (batch.done) {
      scheduleRefresh();
    }
  };
}

function collectRefreshedResults(live: LiveSearch) {
  const matches: SearchMatch[] = [];
  const errors: string[] = [];
  return (batch: SearchBatch) => {
    if (live.needsRefresh || batch.cancelled) {
      return;
    }
    matches.push(...batch.matches);
    errors.push(...batch.errors);
    if (batch.done) {
      return {
        results: live.dismissed.size
          ? matches.filter((match) => !live.dismissed.has(matchKey(match)))
          : matches,
        limited: batch.limited,
        searchErrors: errors,
      };
    }
  };
}

function publishSearchBatch(
  id: string,
  batch: SearchBatch,
  results?: Pick<SearchSession, "results" | "limited" | "searchErrors">,
) {
  if (results || batch.done) {
    patchSearch(id, {
      ...results,
      searching: !batch.done,
      requestId: batch.done ? null : batch.requestId,
    });
  }
  void call("search_ack", { requestId: batch.requestId, sequence: batch.sequence });
  if (batch.done) {
    scheduleRefresh();
  }
}

async function startSearch(id: string, live: LiveSearch, refresh = false) {
  const { query } = live;
  const requestId = crypto.randomUUID();
  const root = useApp.getState().root;
  let completed = false;
  const current = () =>
    useApp.getState().root === root && searchSession(id)?.requestId === requestId;
  patchSearch(id, {
    ...(refresh ? {} : { query, results: [], limited: false, searchErrors: [] }),
    searching: true,
    requestId,
  });
  try {
    await checkpoint(refresh ? { waitForMoves: true, persist: false } : { persist: false });
    if (!current()) {
      return;
    }
    const handleBatch = refresh
      ? (() => {
          const receiveBatch = collectRefreshedResults(live);
          return (batch: SearchBatch) => publishSearchBatch(id, batch, receiveBatch(batch));
        })()
      : createStreamPublisher(id, current);
    const onBatch = channel((batch) => {
      if (!current() || batch.requestId !== requestId) {
        return;
      }
      completed = batch.done;
      handleBatch(batch);
    });
    await call("search_start", { requestId, query, onBatch });
    // Cancellation can reach Rust before search_start has registered the task.
    if (!completed && !current()) {
      void call("search_cancel", { requestId }).catch(() => {});
    }
    if (!refresh && liveSearches.get(id) === live) {
      setApp((s) => ({
        searchHistory: [query.text, ...s.searchHistory.filter((q) => q !== query.text)].slice(
          0,
          30,
        ),
      }));
    }
  } catch (e) {
    if (current()) {
      patchSearch(id, { searching: false, requestId: null, searchErrors: [errorMessage(e)] });
      scheduleRefresh();
    }
  }
}

export function cancelSearch(id = useApp.getState().activeSearchId) {
  liveSearches.delete(id);
  const requestId = searchSession(id)?.requestId;
  if (requestId) {
    void call("search_cancel", { requestId }).catch(() => {});
  }
  patchSearch(id, { requestId: null, searching: false });
  scheduleRefresh();
}

export async function openMatch(match: SearchMatch, side = false, group?: string) {
  const groupId = group ?? useApp.getState().activeGroup;
  const target = {
    pinned: side,
    group: groupId,
    line: match.line,
    column: match.column,
    endLine: match.endLine,
    endColumn: match.endColumn,
  };
  if (match.documentId && models.has(match.documentId)) {
    showDocument(match.documentId, target);
  } else {
    await openPath(match.path, target);
  }
}

let navigationResults: SearchMatch[] = [];
let navigationIndex = -1;
export async function nextSearchResult(direction = 1) {
  const results = searchSession()!.results;
  if (!results.length) {
    return;
  }
  if (results !== navigationResults) {
    navigationResults = results;
    navigationIndex = direction > 0 ? -1 : 0;
  }
  navigationIndex = (navigationIndex + direction + results.length) % results.length;
  await openMatch(results[navigationIndex]);
}

export {
  replaceMatches,
  cancelReplacementPlan,
  undoReplacement,
  retryReplacement,
  recoverInterruptedReplacements,
} from "./replacements";

function appendSearchContext(lines: string[], hits: SearchMatch[], context: number, text: string) {
  const source = text.split(/\r?\n/);
  const included = new Set<number>();
  for (const hit of hits) {
    for (
      let n = Math.max(1, hit.line - context);
      n <= Math.min(source.length, hit.endLine + context);
      n++
    ) {
      included.add(n);
    }
  }
  let previous = 0;
  for (const n of [...included].sort((a, b) => a - b)) {
    if (previous && n > previous + 1) {
      lines.push("  …");
    }
    const hit = hits.find((h) => h.line === n);
    lines.push(hit ? `  ${n}:${hit.column}: ${source[n - 1]}` : `  ${n}: ${source[n - 1]}`);
    previous = n;
  }
}

function searchContextDocument(path: string, hits: SearchMatch[]) {
  const doc = hits[0].documentId
    ? useApp.getState().docs[hits[0].documentId]
    : Object.values(useApp.getState().docs).find(
        (d) => d.path && normalize(d.path) === normalize(path),
      );
  if (doc && !isTextDocument(doc)) {
    throw new Error("This file is no longer a text document.");
  }

  return doc;
}

export async function createSearchEditor(
  query = searchSession()!.query,
  matches = searchSession()!.results,
  id?: string,
) {
  const lines = [
    `# Query: ${JSON.stringify(query)}`,
    "# Search results — edits here do not change source files.",
    "",
  ];
  const files = new Map<string, SearchMatch[]>();
  for (const match of matches) {
    let hits = files.get(match.path);
    if (!hits) {
      hits = [];
      files.set(match.path, hits);
    }
    hits.push(match);
  }
  for (const [path, hits] of files) {
    lines.push(`${path}:`);
    const context = Math.min(20, Math.max(0, query.context || 0));
    if (!context) {
      for (const hit of hits) {
        lines.push(`  ${hit.line}:${hit.column}: ${hit.preview.replace(/\r?\n/g, "\n      ")}`);
      }
      continue;
    }
    try {
      const doc = searchContextDocument(path, hits);
      const text = doc
        ? models.get(doc.id)!.getValue()
        : (await call<DiskDocument>("read_document", { path })).text;
      appendSearchContext(lines, hits, context, text);
    } catch (e) {
      lines.push(`  # Context unavailable: ${errorMessage(e)}`);
    }
  }
  if (id && models.has(id)) {
    const m = models.get(id)!;
    m.pushStackElement();
    m.pushEditOperations(
      [],
      [{ range: m.getFullModelRange(), text: lines.join("\n") }],
      () => null,
    );
    m.pushStackElement();
    patchDoc(id, { searchQuery: query });
    return id;
  }
  return newDocument(lines.join("\n"), "Search.code-search", query);
}
