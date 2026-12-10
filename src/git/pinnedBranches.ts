import { create } from "zustand";
import { branchReference, type GitBranch } from "./branchName";

export const PINNED_BRANCHES_STORAGE_KEY = "litecode.git.pinnedBranches.v1";

type PinnedBranchesByRepository = Record<string, string[]>;

type PinnedBranchStore = {
  byRepository: PinnedBranchesByRepository;
};

const EMPTY_PINNED_BRANCHES: readonly string[] = [];

export function repositoryPinKey(repository: string): string {
  let normalized = repository
    .replace(/^\\\\\?\\UNC\\/, "\\\\")
    .replace(/^\\\\\?\\/, "")
    .replace(/\\/g, "/")
    .toLowerCase();
  while (normalized.endsWith("/")) {
    normalized = normalized.slice(0, -1);
  }
  return normalized;
}

function getStorage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function parsePinnedBranches(raw: string | null): PinnedBranchesByRepository {
  if (!raw) {
    return {};
  }
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const result: PinnedBranchesByRepository = {};
    for (const [key, value] of Object.entries(parsed)) {
      if (!Array.isArray(value)) {
        continue;
      }
      const normalizedKey = repositoryPinKey(key);
      if (!normalizedKey) {
        continue;
      }
      const refs = [
        ...new Set([
          ...(result[normalizedKey] ?? []),
          ...value.filter((item): item is string => typeof item === "string" && item.length > 0),
        ]),
      ];
      if (refs.length > 0) {
        result[normalizedKey] = refs;
      }
    }
    return result;
  } catch {
    return {};
  }
}

function readStoredPinnedBranches(): PinnedBranchesByRepository {
  const storage = getStorage();
  if (!storage) {
    return {};
  }
  try {
    return parsePinnedBranches(storage.getItem(PINNED_BRANCHES_STORAGE_KEY));
  } catch {
    return {};
  }
}

function writeStoredPinnedBranches(byRepository: PinnedBranchesByRepository) {
  const storage = getStorage();
  if (!storage) {
    return;
  }
  try {
    if (Object.keys(byRepository).length === 0) {
      storage.removeItem(PINNED_BRANCHES_STORAGE_KEY);
    } else {
      storage.setItem(PINNED_BRANCHES_STORAGE_KEY, JSON.stringify(byRepository));
    }
  } catch {
    // Ignore storage quota or access errors so pinning still works for the current session.
  }
}

const usePinnedBranchStore = create<PinnedBranchStore>(() => ({
  byRepository: readStoredPinnedBranches(),
}));

if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === PINNED_BRANCHES_STORAGE_KEY || event.key === null) {
      usePinnedBranchStore.setState({ byRepository: readStoredPinnedBranches() });
    }
  });
}

export function reloadPinnedBranches() {
  usePinnedBranchStore.setState({ byRepository: readStoredPinnedBranches() });
}

export function getPinnedBranches(repository: string): readonly string[] {
  return (
    usePinnedBranchStore.getState().byRepository[repositoryPinKey(repository)] ??
    EMPTY_PINNED_BRANCHES
  );
}

export function usePinnedBranches(repository: string | undefined): readonly string[] {
  const key = repository ? repositoryPinKey(repository) : null;
  return usePinnedBranchStore((state) =>
    key ? (state.byRepository[key] ?? EMPTY_PINNED_BRANCHES) : EMPTY_PINNED_BRANCHES,
  );
}

export function togglePinnedBranch(repository: string, branch: GitBranch): boolean {
  const key = repositoryPinKey(repository);
  const ref = branchReference(branch);
  const previous = usePinnedBranchStore.getState().byRepository;
  const current = previous[key] ?? EMPTY_PINNED_BRANCHES;
  const pinned = !current.includes(ref);
  const nextRefs = pinned ? [...current, ref] : current.filter((item) => item !== ref);
  const nextByRepository: PinnedBranchesByRepository = { ...previous };
  if (nextRefs.length > 0) {
    nextByRepository[key] = nextRefs;
  } else {
    delete nextByRepository[key];
  }
  usePinnedBranchStore.setState({ byRepository: nextByRepository });
  writeStoredPinnedBranches(nextByRepository);
  return pinned;
}

export function unpinBranch(repository: string, branch: GitBranch) {
  const key = repositoryPinKey(repository);
  const ref = branchReference(branch);
  const previous = usePinnedBranchStore.getState().byRepository;
  const current = previous[key];
  if (!current?.includes(ref)) {
    return;
  }
  const nextRefs = current.filter((item) => item !== ref);
  const nextByRepository: PinnedBranchesByRepository = { ...previous };
  if (nextRefs.length > 0) {
    nextByRepository[key] = nextRefs;
  } else {
    delete nextByRepository[key];
  }
  usePinnedBranchStore.setState({ byRepository: nextByRepository });
  writeStoredPinnedBranches(nextByRepository);
}
