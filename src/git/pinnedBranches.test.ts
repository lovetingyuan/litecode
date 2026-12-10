import { beforeEach, describe, expect, it, vi } from "vitest";
import { branchReference, type GitBranch } from "./branchName";
import {
  PINNED_BRANCHES_STORAGE_KEY,
  getPinnedBranches,
  reloadPinnedBranches,
  repositoryPinKey,
  togglePinnedBranch,
  unpinBranch,
} from "./pinnedBranches";

function createMemoryStorage(): Storage {
  const entries = new Map<string, string>();
  return {
    get length() {
      return entries.size;
    },
    clear() {
      entries.clear();
    },
    getItem(key: string) {
      return entries.get(key) ?? null;
    },
    key(index: number) {
      return [...entries.keys()][index] ?? null;
    },
    removeItem(key: string) {
      entries.delete(key);
    },
    setItem(key: string, value: string) {
      entries.set(key, value);
    },
  };
}

const branch = (name: string, remote = false): GitBranch => ({
  name,
  current: false,
  remote,
  upstream: null,
  worktree: false,
});

describe("pinned branches", () => {
  let storage: Storage;

  beforeEach(() => {
    storage = createMemoryStorage();
    vi.stubGlobal("window", { localStorage: storage });
    reloadPinnedBranches();
  });

  it("toggles, persists, and isolates pinned branches per repository", () => {
    const localMain = branch("main");
    const remoteMain = branch("origin/main", true);

    expect(togglePinnedBranch("C:\\Repo\\One\\", localMain)).toBe(true);
    expect(togglePinnedBranch("c:/repo/one", remoteMain)).toBe(true);
    expect(togglePinnedBranch("C:/Repo/Two", localMain)).toBe(true);

    expect(getPinnedBranches("c:\\repo\\one")).toEqual([
      branchReference(localMain),
      branchReference(remoteMain),
    ]);
    expect(getPinnedBranches("C:/Repo/Two/")).toEqual([branchReference(localMain)]);

    reloadPinnedBranches();
    expect(getPinnedBranches("C:/Repo/One")).toEqual([
      branchReference(localMain),
      branchReference(remoteMain),
    ]);

    expect(togglePinnedBranch("C:/Repo/One", localMain)).toBe(false);
    expect(getPinnedBranches("C:/Repo/One")).toEqual([branchReference(remoteMain)]);

    unpinBranch("C:/Repo/One", remoteMain);
    expect(getPinnedBranches("C:/Repo/One")).toEqual([]);
    expect(getPinnedBranches("C:/Repo/Two")).toEqual([branchReference(localMain)]);

    unpinBranch("C:/Repo/Two", localMain);
    expect(storage.getItem(PINNED_BRANCHES_STORAGE_KEY)).toBeNull();
  });

  it("ignores invalid storage data and merges equivalent repository path keys", () => {
    storage.setItem(PINNED_BRANCHES_STORAGE_KEY, "{broken json");
    reloadPinnedBranches();
    expect(getPinnedBranches("C:/Repo")).toEqual([]);

    storage.setItem(
      PINNED_BRANCHES_STORAGE_KEY,
      JSON.stringify({
        "C:\\Repo\\": ["refs/heads/main", "", 123],
        "c:/repo": ["refs/heads/main", "refs/remotes/origin/dev"],
        bad: "not-an-array",
      }),
    );
    reloadPinnedBranches();
    expect(repositoryPinKey("\\\\?\\C:\\Repo\\")).toBe("c:/repo");
    expect(getPinnedBranches("\\\\?\\C:\\Repo")).toEqual([
      "refs/heads/main",
      "refs/remotes/origin/dev",
    ]);
  });
});
