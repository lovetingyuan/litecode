import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { errorMessage } from "../core/bridge";
import { readGitHistory } from "../git/git";
import {
  HISTORY_PAGE_SIZE,
  HISTORY_ROW_HEIGHT,
  historyDates,
  appendHistoryCommits,
  shouldKeepHistoryOnRefresh,
  shouldLoadMoreHistory,
} from "../git/history";
import { notifyError } from "../store/store";
import type { GitHistoryCommit, GitHistoryQuery, HistoryFilters } from "../types/gitHistory";
import type { GitRepository } from "../types/types";

type UseGitHistoryOptions = Readonly<{
  repository: GitRepository;
  filters: HistoryFilters;
  root: string | null;
  session: number | null;
  infoVersion: number;
  active: boolean;
  busy: boolean;
}>;

type HistoryState = {
  contextKey: string;
  head: string | null;
  commits: GitHistoryCommit[];
  nextSkip: number | null;
  filter: GitHistoryQuery["filter"] | null;
  loading: boolean;
  loadingMore: boolean;
  error: string | null;
  loadMoreError: string | null;
};

type SnapshotState = {
  contextKey: string;
  head: string | null;
  count: number;
  hasError: boolean;
};

type LoadedKey = {
  contextKey: string;
  infoVersion: number;
  attempt: number;
};

function initialHistoryState(contextKey: string): HistoryState {
  return {
    contextKey,
    head: null,
    commits: [],
    nextSkip: null,
    filter: null,
    loading: true,
    loadingMore: false,
    error: null,
    loadMoreError: null,
  };
}

function sameLoadedKey(loaded: LoadedKey | null, next: LoadedKey): boolean {
  return (
    loaded !== null &&
    loaded.contextKey === next.contextKey &&
    loaded.infoVersion === next.infoVersion &&
    loaded.attempt === next.attempt
  );
}

export function useGitHistory({
  repository,
  filters,
  root,
  session,
  infoVersion,
  active,
  busy,
}: UseGitHistoryOptions) {
  const contextKey = JSON.stringify([
    root,
    session,
    repository.path,
    repository.branch,
    repository.detached,
    repository.operation,
    filters,
  ]);
  const rowHeight = filters.text ? 66 : HISTORY_ROW_HEIGHT;
  const [history, setHistory] = useState<HistoryState>(() => initialHistoryState(contextKey));
  const [attempt, setAttempt] = useState(0);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(0);

  const hostRef = useRef<HTMLDivElement>(null);
  const generationRef = useRef(0);
  const loadingMoreRef = useRef(false);
  const loadedRef = useRef<LoadedKey | null>(null);
  const snapshotRef = useRef<SnapshotState>({
    contextKey,
    head: null,
    count: 0,
    hasError: false,
  });

  useEffect(() => {
    return () => {
      generationRef.current += 1;
      loadingMoreRef.current = false;
    };
  }, []);

  useLayoutEffect(() => {
    const element = hostRef.current;
    if (!element) {
      return;
    }
    const updateHeight = () => setViewportHeight(element.clientHeight);
    updateHeight();
    const observer = new ResizeObserver(updateHeight);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (snapshotRef.current.contextKey !== contextKey) {
      generationRef.current += 1;
      loadingMoreRef.current = false;
      loadedRef.current = null;
      snapshotRef.current = { contextKey, head: null, count: 0, hasError: false };
      hostRef.current?.scrollTo({ top: 0 });
      setScrollTop(0);
      setHistory((prev) => ({ ...initialHistoryState(contextKey), head: prev.head }));
    }
    const loadKey: LoadedKey = { contextKey, infoVersion, attempt };
    if (!active || busy || sameLoadedKey(loadedRef.current, loadKey)) {
      return;
    }

    const generation = ++generationRef.current;
    loadingMoreRef.current = false;
    if (snapshotRef.current.count === 0) {
      setHistory((prev) => ({ ...prev, loading: true, error: null, loadMoreError: null }));
    }

    const filter = {
      text: filters.text,
      authors: filters.authors,
      ...historyDates(filters.period),
    };
    void readGitHistory(repository.path, { filter, head: null, skip: 0, limit: HISTORY_PAGE_SIZE })
      .then((page) => {
        if (generation !== generationRef.current) {
          return;
        }
        loadedRef.current = loadKey;
        const current = snapshotRef.current;
        if (
          !filters.period &&
          !current.hasError &&
          current.contextKey === contextKey &&
          shouldKeepHistoryOnRefresh(current.head, current.count, page)
        ) {
          setHistory((prev) =>
            prev.loading || prev.loadingMore || prev.error
              ? { ...prev, loading: false, loadingMore: false, error: null }
              : prev,
          );
          return;
        }
        snapshotRef.current = {
          contextKey,
          head: page.head,
          count: page.commits.length,
          hasError: false,
        };
        hostRef.current?.scrollTo({ top: 0 });
        setScrollTop(0);
        setHistory({
          contextKey,
          head: page.head,
          commits: page.commits,
          nextSkip: page.nextSkip,
          filter,
          loading: false,
          loadingMore: false,
          error: null,
          loadMoreError: null,
        });
      })
      .catch((reason) => {
        if (generation !== generationRef.current) {
          return;
        }
        loadedRef.current = loadKey;
        const message = errorMessage(reason);
        if (snapshotRef.current.count === 0) {
          snapshotRef.current = { ...snapshotRef.current, hasError: true };
          setHistory((prev) => ({ ...prev, loading: false, loadingMore: false, error: message }));
          return;
        }
        notifyError(reason);
        setHistory((prev) => ({ ...prev, loading: false, loadingMore: false }));
      });
  }, [active, busy, contextKey, infoVersion, attempt, repository.path, filters]);

  function loadMore() {
    if (
      !active ||
      busy ||
      loadingMoreRef.current ||
      history.loading ||
      history.contextKey !== contextKey ||
      history.nextSkip === null ||
      !history.filter ||
      !history.head
    ) {
      return;
    }
    const generation = generationRef.current;
    const head = history.head;
    const existing = history.commits;
    loadingMoreRef.current = true;
    setHistory((prev) => ({ ...prev, loadingMore: true, loadMoreError: null }));

    void readGitHistory(repository.path, {
      head,
      skip: history.nextSkip,
      filter: history.filter,
      limit: HISTORY_PAGE_SIZE,
    })
      .then((page) => {
        if (generation !== generationRef.current) {
          return;
        }
        loadingMoreRef.current = false;
        const commits = appendHistoryCommits(existing, page.commits);
        snapshotRef.current = {
          contextKey,
          head,
          count: commits.length,
          hasError: false,
        };
        setHistory((prev) => ({
          ...prev,
          commits,
          nextSkip: page.nextSkip,
          loadingMore: false,
          loadMoreError: null,
        }));
      })
      .catch((reason) => {
        if (generation !== generationRef.current) {
          return;
        }
        loadingMoreRef.current = false;
        setHistory((prev) => ({
          ...prev,
          loadingMore: false,
          loadMoreError: errorMessage(reason),
        }));
      });
  }

  const canAutoLoadMore =
    active &&
    !busy &&
    !history.loading &&
    !history.loadingMore &&
    !history.loadMoreError &&
    history.nextSkip !== null &&
    history.commits.length > 0 &&
    shouldLoadMoreHistory(scrollTop, viewportHeight, history.commits.length, rowHeight);

  useEffect(() => {
    if (canAutoLoadMore) {
      loadMore();
    }
  });

  function handleScroll(nextScrollTop: number) {
    setScrollTop(nextScrollTop);
    if (
      !history.loadMoreError &&
      shouldLoadMoreHistory(nextScrollTop, viewportHeight, history.commits.length, rowHeight)
    ) {
      loadMore();
    }
  }

  function retry() {
    setAttempt((value) => value + 1);
  }

  return {
    hostRef,
    rowHeight,
    history,
    scrollTop,
    viewportHeight,
    handleScroll,
    loadMore,
    retry,
  };
}
