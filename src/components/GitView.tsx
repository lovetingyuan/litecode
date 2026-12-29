import searchStyles from "./SearchView.module.css";
import { treeTheme } from "../styles/theme";
import gitStyles from "../styles/git.module.css";
import workbenchStyles from "../styles/workbench.module.css";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
} from "react";
import { Allotment, type AllotmentHandle } from "allotment";
import { FileTree, useFileTree, useFileTreeSelection } from "@pierre/trees/react";
import { treeIcons } from "../explorer/treeIcons";
import { themeToTreeStyles, type GitStatusEntry } from "@pierre/trees";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useApp, setApp, notify, notifyError } from "../store/store";
import { basename, normalize, scheduleBackup } from "../editor/documents";
import { openFolder } from "../core/commands";
import { actionButtonClass, Icon, IconButton, FileIcon, LoadingButton } from "./ui";
import { GitCommitDialog } from "./GitCommitDialog";
import { GitHistoryPanel } from "./GitHistoryPanel";
import { PaneLayout } from "./EditorGrid";
import {
  addPaneWeights,
  changePaneSizes,
  resizedPaneWeights,
  type PaneWeights,
} from "../git/panes";
import { remoteWebUrl } from "../git/remotes";
import {
  branchDifference,
  branchReference,
  branchSwitchTarget,
  copyBranchName,
  createBranch,
  sortBranches,
  switchBranch,
  type GitBranch,
} from "../git/branches";
import {
  getPinnedBranches,
  togglePinnedBranch,
  unpinBranch,
  usePinnedBranches,
} from "../git/pinnedBranches";
import {
  changePaths,
  gitContext,
  openGitDiff,
  openGitSource,
  readGitInfo,
  refreshGitPanel,
  runGitOperation,
  selectedRepository,
} from "../git/git";
import { filesForSelection, groupChanges, visibleRange, type ChangeGroup } from "../git/changes";
import type { GitTab } from "../types/gitHistory";
import type {
  GitChange,
  GitDiffResource,
  GitInfo,
  GitOperation,
  GitRepository,
} from "../types/types";
import sidebarScrollbarCSS from "../styles/sidebar-scrollbar.css?raw";

const gitTabs: readonly [GitTab, string][] = [
  ["changes", "Changes"],
  ["history", "History"],
  ["info", "Repository"],
];
const groups: [ChangeGroup, string][] = [
  ["conflicts", "Merge Changes"],
  ["staged", "Staged Changes"],
  ["changes", "Changes"],
  ["untracked", "Untracked Files"],
];
type GitSyncKind = "fetch" | "pull" | "pullRebase" | "push";
const syncActions: readonly [GitSyncKind, string, boolean][] = [
  ["fetch", "Fetch", false],
  ["pull", "Pull", true],
  ["pullRebase", "Pull (Rebase)", true],
  ["push", "Push", true],
];
const report = (error: unknown) => notifyError(error);

function gitStatusClass(status: string | undefined) {
  let statusClass;
  if (status === "M" || status === "R") {
    statusClass = "text-git-modified";
  } else {
    if (status === "A" || status === "U") {
      statusClass = "text-git-added";
    } else {
      if (status === "D" || status === "!") {
        statusClass = "text-git-deleted";
      } else {
        statusClass = "";
      }
    }
  }

  return statusClass;
}

function nextGitTab(current: GitTab, key: string): GitTab | null {
  const index = gitTabs.findIndex(([id]) => id === current);
  if (key === "Home") {
    return gitTabs[0][0];
  }
  if (key === "End") {
    return gitTabs[gitTabs.length - 1][0];
  }
  if (key === "ArrowRight") {
    return gitTabs[(index + 1) % gitTabs.length][0];
  }
  if (key === "ArrowLeft") {
    return gitTabs[(index - 1 + gitTabs.length) % gitTabs.length][0];
  }
  return null;
}

function warnIfNoRemotes(remotes: GitInfo["remotes"]) {
  if (!remotes.length) {
    notify("This repository has no configured remote.");
  }
}
function requestForRemote(kind: "fetch" | "push", remote: string): GitOperation {
  return kind === "fetch" ? { kind, remote } : { kind: "push", remote };
}

function GitRemoteAddress({
  remote,
  kind,
  address,
}: Readonly<{
  remote: string;
  kind: "Fetch" | "Push";
  address: string | null;
}>) {
  if (!address) {
    return null;
  }
  const url = remoteWebUrl(address);
  return (
    <div
      className={`git-remote-address flex items-center gap-2 min-w-0 ${gitStyles["git-remote-address"]}`}
    >
      <strong title={remote}>{remote}</strong>
      <code title={address} aria-label={`${kind} URL`}>
        {url ? (
          <a
            href={url}
            className="text-link hover:underline focus-visible:underline"
            aria-label={`Open ${remote} ${kind.toLowerCase()} URL`}
            onClick={(event) => {
              event.preventDefault();
              void openUrl(url).catch(report);
            }}
          >
            {address}
          </a>
        ) : (
          address
        )}
      </code>
    </div>
  );
}

function BranchDifference({
  difference,
}: Readonly<{ difference: ReturnType<typeof branchDifference> }>) {
  return (
    <span>
      {difference && (
        <>
          (
          <span className={difference.behind > 0 ? "text-link" : undefined}>
            ↓{difference.behind} behind
          </span>
          {" · "}
          <span className={difference.ahead > 0 ? "text-git-added" : undefined}>
            ↑{difference.ahead} ahead
          </span>
          )
        </>
      )}
    </span>
  );
}

function GitBranchRow({
  branch,
  branches,
  pinned,
  pinnedEnd,
  branchDisabled,
  switching,
  onSwitch,
  onCreate,
  onDelete,
  onTogglePin,
}: Readonly<{
  branch: GitBranch;
  branches: GitBranch[];
  pinned: boolean;
  pinnedEnd: boolean;
  branchDisabled: boolean;
  switching: boolean;
  onSwitch: () => void;
  onCreate: () => void;
  onDelete: () => void;
  onTogglePin: () => void;
}>) {
  const target = branchSwitchTarget(branch, branches);
  const switchDisabled = branchDisabled || target.kind === "blocked";
  let branchIcon;
  if (branch.remote) {
    branchIcon = "cloud";
  } else if (branch.current) {
    branchIcon = "check";
  } else {
    branchIcon = branch.worktree ? "worktree" : "git-branch";
  }
  return (
    <div
      className={`git-branch-row flex items-center gap-[6px] min-h-[29px] ${gitStyles["git-branch-row"]}`}
      data-pinned={pinned || undefined}
      data-pinned-end={pinnedEnd || undefined}
    >
      <button
        title={branch.name}
        aria-label={branch.name}
        aria-current={branch.current ? "true" : undefined}
        aria-busy={switching}
        disabled={switchDisabled}
        onClick={onSwitch}
      >
        <Icon name={branchIcon} />
        <span>{branch.name}</span>
        {branch.worktree && <small>worktree</small>}
      </button>
      <div
        className={`git-branch-actions flex items-center shrink-0 gap-[2px] ${gitStyles["git-branch-actions"]}`}
      >
        <IconButton
          icon="add"
          label={`Create Branch from ${branch.name}`}
          disabled={branchDisabled}
          onClick={onCreate}
        />
        <IconButton
          icon="copy"
          label={`Copy Branch Name ${branch.name}`}
          onClick={() => void copyBranchName(branch).catch(report)}
        />
        {!branch.remote && (
          <IconButton
            icon="trash"
            label={`Delete Branch ${branch.name}`}
            disabled={branchDisabled || branch.current || branch.worktree}
            onClick={onDelete}
          />
        )}
        <IconButton
          icon={pinned ? "pinned" : "pin"}
          label={pinned ? `Unpin Branch ${branch.name}` : `Pin Branch ${branch.name}`}
          data-pinned={pinned || undefined}
          onClick={onTogglePin}
        />
      </div>
      {switching && (
        <span role="status" aria-label={`Switching to ${branch.name}`}>
          <span
            className={`spinner block w-3 h-3 shrink-0 border-[2px] border-button-secondary rounded-full ${workbenchStyles["spinner"]}`}
            aria-hidden="true"
          />
        </span>
      )}
    </div>
  );
}

export function GitView() {
  const root = useApp((s) => s.root);
  const git = useApp((s) => s.gitState);
  const infoVersion = useApp((s) => s.gitInfoVersion);
  const selected = useApp((s) => s.gitRepository);
  const tab = useApp((s) => s.gitTab);
  const layout = useApp((s) => s.gitLayout);
  const active = useApp((s) => s.sidebar === "git" && s.view === "editor");
  const repository = selectedRepository();
  const repositoryPath = repository?.path;
  const branch = repository?.branch;
  const detached = repository?.detached;
  const operation = repository?.operation;
  const busy = useApp((s) => (repository ? s.gitBusy[repository.path] : undefined));
  const [details, setDetails] = useState<{
    path: string;
    root: string | null;
    session: typeof git.session;
    branch: typeof branch;
    detached: typeof detached;
    operation: typeof operation;
    info: GitInfo;
  } | null>(null);
  const info =
    details &&
    details.path === repositoryPath &&
    details.root === root &&
    details.session === git.session
      ? details.info
      : null;
  // Metadata invalidation refreshes details silently; it does not make actions unavailable.
  const currentInfo =
    details &&
    details.branch === branch &&
    details.detached === detached &&
    details.operation === operation &&
    !busy
      ? info
      : null;
  const [refreshing, setRefreshing] = useState(false);
  const [syncSuccess, setSyncSuccess] = useState<string | null>(null);
  const [syncPending, setSyncPending] = useState<string | null>(null);
  const syncWorking = useRef(false);
  const syncBusy = busy ?? syncPending;
  const syncGeneration = useRef(0);
  const syncSuccessTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useLayoutEffect(() => {
    setSyncSuccess(null);
    setSyncPending(null);
    syncWorking.current = false;
    return () => {
      syncGeneration.current += 1;
      clearTimeout(syncSuccessTimer.current);
    };
  }, [root, repositoryPath, git.session]);
  const [branchPending, setBranchPending] = useState(false);
  const [switchingBranch, setSwitchingBranch] = useState<string | null>(null);
  const [branchSearch, setBranchSearch] = useState("");
  const branchSearchInputRef = useRef<HTMLInputElement>(null);
  const [branchSearchOpen, setBranchSearchOpen] = useState(false);
  useEffect(() => {
    setBranchSearch("");
    setBranchSearchOpen(false);
  }, [root, repositoryPath, git.session]);
  const pinnedBranchRefs = usePinnedBranches(repositoryPath);
  const pinnedBranchSet = new Set(pinnedBranchRefs);
  const branchQuery = branchSearch.trim().toLowerCase();
  const matchedBranches = branchQuery
    ? (info?.branches.filter((branch) => branch.name.toLowerCase().includes(branchQuery)) ?? [])
    : (info?.branches ?? []);
  const visibleBranches = sortBranches(matchedBranches, pinnedBranchSet);
  const pinnedVisibleCount = visibleBranches.reduce(
    (count, item) => count + (pinnedBranchSet.has(branchReference(item)) ? 1 : 0),
    0,
  );
  const branchWorking = useRef(false);
  useEffect(() => {
    if (repositoryPath && selected !== repositoryPath) {
      setApp({ gitRepository: repositoryPath });
    }
  }, [repositoryPath, selected]);
  useEffect(() => {
    if (!active || !repositoryPath || busy) {
      return;
    }
    let cancelled = false;
    void readGitInfo(repositoryPath)
      .then((result) => {
        if (!cancelled) {
          setDetails({
            path: repositoryPath,
            root,
            session: git.session,
            branch,
            detached,
            operation,
            info: result,
          });
        }
      })
      .catch((e) => {
        if (!cancelled) {
          report(e);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [active, repositoryPath, root, git.session, infoVersion, branch, detached, operation, busy]);

  async function refresh() {
    setRefreshing(true);
    try {
      await refreshGitPanel();
    } catch (error) {
      report(error);
    } finally {
      setRefreshing(false);
    }
  }
  async function choose(
    title: string,
    items: { id: string; label: string; description?: string }[],
  ): Promise<string | null> {
    if (!items.length) {
      notify("No matching Git targets. Fetch or configure a remote first.");
      return null;
    }
    return new Promise((resolve) => {
      let settled = false;
      const unsubscribe = useApp.subscribe((s) => {
        if (!s.quick && !settled) {
          queueMicrotask(() => {
            if (!settled) {
              settled = true;
              unsubscribe();
              resolve(null);
            }
          });
        }
      });
      setApp({
        quick: {
          title,
          items: items.map((item) => ({
            ...item,
            run: () => {
              settled = true;
              unsubscribe();
              resolve(item.id);
            },
          })),
        },
      });
    });
  }
  async function chooseSyncRequest(
    kind: GitSyncKind,
    info: GitInfo,
    valid: () => boolean,
  ): Promise<GitOperation | null> {
    if (kind === "fetch" || (kind === "push" && !info.upstream)) {
      const remote =
        info.remotes.length === 1
          ? info.remotes[0].name
          : await choose(
              "Select Remote",
              info.remotes.map((r) => ({
                id: r.name,
                label: r.name,
                description: r.fetch ?? "",
              })),
            );
      if (!valid()) {
        return null;
      }
      if (!remote) {
        warnIfNoRemotes(info.remotes);
        return null;
      }
      return requestForRemote(kind, remote);
    }
    if (kind === "push") {
      return { kind: "push" };
    }
    const request: GitOperation = { kind: "pull", rebase: kind === "pullRebase" };
    if (info.upstream) {
      return request;
    }
    const pinned = repositoryPath ? new Set(getPinnedBranches(repositoryPath)) : undefined;
    const target = await choose(
      "Select Branch to Pull",
      sortBranches(
        info.branches.filter((b) => b.remote),
        pinned,
      ).map((b) => ({
        id: b.name,
        label: b.name,
      })),
    );
    if (!valid()) {
      return null;
    }
    const remote = info.remotes.find((r) => target?.startsWith(r.name + "/"));
    if (!target || !remote) {
      return null;
    }
    return {
      ...request,
      remote: remote.name,
      branch: target.slice(remote.name.length + 1),
    };
  }
  function finishSync(completed: boolean, kind: string, generation: number) {
    if (!completed || generation !== syncGeneration.current) {
      return;
    }
    setSyncSuccess(kind);
    syncSuccessTimer.current = setTimeout(() => setSyncSuccess(null), 1500);
  }
  async function sync(kind: GitSyncKind) {
    if (!repository || !currentInfo || busy || syncWorking.current) {
      return;
    }
    const context = gitContext(repository.path);
    const generation = ++syncGeneration.current;
    const valid = () => {
      const state = useApp.getState();
      const selected = selectedRepository();
      return (
        generation === syncGeneration.current &&
        state.root === context.expectedRoot &&
        state.gitState.session === context.session &&
        selected?.path === repository.path &&
        selected.branch === repository.branch &&
        selected.detached === repository.detached &&
        selected.operation === repository.operation &&
        (kind === "fetch" || (!selected.detached && !selected.operation)) &&
        !state.gitBusy[repository.path]
      );
    };
    if (!valid()) {
      return;
    }
    syncWorking.current = true;
    setSyncPending(kind);
    clearTimeout(syncSuccessTimer.current);
    setSyncSuccess(null);
    try {
      const info = await readGitInfo(repository.path);
      if (
        !valid() ||
        info.detached !== repository.detached ||
        (!info.detached && info.branch !== repository.branch) ||
        info.operation !== repository.operation
      ) {
        return;
      }
      const request = await chooseSyncRequest(kind, info, valid);
      if (!request || !valid()) {
        return;
      }
      finishSync(await runGitOperation(repository.path, request), kind, generation);
    } catch (error) {
      if (valid()) {
        report(error);
      }
    } finally {
      if (generation === syncGeneration.current) {
        syncWorking.current = false;
        setSyncPending(null);
      }
    }
  }
  async function branchAction(action: () => Promise<unknown>, branch: string | null = null) {
    if (branchWorking.current) {
      return;
    }
    branchWorking.current = true;
    setBranchPending(true);
    setSwitchingBranch(branch);
    try {
      await action();
    } catch (error) {
      report(error);
    } finally {
      branchWorking.current = false;
      setBranchPending(false);
      setSwitchingBranch(null);
    }
  }
  const branchDisabled =
    !!syncBusy || branchPending || !currentInfo || !!info?.operation || !!repository?.operation;
  const difference = repository ? branchDifference(info, repository) : null;
  const chooseBranch = (branches: GitInfo["branches"]) =>
    choose(
      "Select Local Tracking Branch",
      sortBranches(
        branches,
        repositoryPath ? new Set(getPinnedBranches(repositoryPath)) : undefined,
      ).map((b) => ({
        id: b.name,
        label: b.name,
        description: b.upstream ?? undefined,
      })),
    );
  function closeEmptyBranchSearch() {
    if (!branchQuery) {
      setBranchSearchOpen(false);
    }
  }
  function handleBranchSearchKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setBranchSearch("");
    }
  }
  const branchSearchControl = branchSearchOpen ? (
    <div className="relative w-full max-w-48">
      <input
        ref={branchSearchInputRef}
        autoFocus
        className="w-full h-6 pr-6"
        placeholder="Search branches"
        aria-label="Search branches"
        value={branchSearch}
        onChange={(event) => setBranchSearch(event.target.value)}
        onBlur={(event) => {
          if (!event.currentTarget.parentElement?.contains(event.relatedTarget)) {
            closeEmptyBranchSearch();
          }
        }}
        onKeyDown={handleBranchSearchKeyDown}
      />
      <IconButton
        icon="close"
        label="Clear branch search"
        className="absolute right-0 top-0"
        onMouseDown={(event) => event.preventDefault()}
        onClick={() => {
          if (!branchQuery) {
            setBranchSearchOpen(false);
            return;
          }
          setBranchSearch("");
          branchSearchInputRef.current?.focus();
        }}
        onBlur={closeEmptyBranchSearch}
      />
    </div>
  ) : (
    <IconButton icon="search" label="Search branches" onClick={() => setBranchSearchOpen(true)} />
  );
  function renderGitContent() {
    let content;
    if (!root) {
      content = (
        <div
          className={`git-empty py-[25px] px-[14px] text-center text-muted text-[12px] ${gitStyles["git-empty"]}`}
        >
          <Icon name="source-control" />
          <p>Open a folder to use Source Control.</p>
          <button className={actionButtonClass} onClick={() => void openFolder().catch(report)}>
            Open Folder
          </button>
        </div>
      );
    } else {
      if (!repository) {
        content = (
          <div
            className={`git-empty py-[25px] px-[14px] text-center text-muted text-[12px] ${gitStyles["git-empty"]}`}
          >
            <p>{git.root ? "No Git repository found." : "Discovering repositories…"}</p>
            <button className={actionButtonClass} onClick={() => void refresh()}>
              Refresh
            </button>
          </div>
        );
      } else {
        content = (
          <>
            <div
              className={`git-tabs flex shrink-0 min-h-8 py-0 px-[10px] border-b border-b-panel ${gitStyles["git-tabs"]}`}
              role="tablist"
              aria-label="Source Control tabs"
              onKeyDown={(e) => {
                const next = nextGitTab(tab, e.key);
                if (next) {
                  e.preventDefault();
                  setApp({ gitTab: next });
                  scheduleBackup();
                  document.getElementById(`git-tab-${next}`)?.focus();
                }
              }}
            >
              {gitTabs.map(([id, label]) => (
                <button
                  key={id}
                  id={`git-tab-${id}`}
                  role="tab"
                  tabIndex={tab === id ? 0 : -1}
                  aria-selected={tab === id}
                  aria-controls={`git-panel-${id}`}
                  onClick={() => {
                    setApp({ gitTab: id });
                    scheduleBackup();
                  }}
                >
                  {label}
                </button>
              ))}
            </div>
            <div
              className={`git-branch-heading flex items-center gap-[7px] min-w-0 text-[12px] ${gitStyles["git-branch-heading"]}`}
              title={repository.branch ?? repository.path}
            >
              <Icon name="git-branch" />
              <strong>
                {repository.branch ?? "No commits yet"}
                {repository.detached ? " (detached)" : ""}
              </strong>
              <BranchDifference difference={difference} />
            </div>
            <div
              className={`git-sync-actions flex flex-wrap gap-[5px] ${gitStyles["git-sync-actions"]}`}
              aria-label="Git remote actions"
            >
              {syncActions.map(([kind, label, needsBranch]) => (
                <LoadingButton
                  key={kind}
                  className={`${actionButtonClass} compact`}
                  aria-label={label}
                  data-success={syncSuccess === kind}
                  loading={syncBusy === kind}
                  loadingDisplay="overlay"
                  overlayContent={
                    syncSuccess === kind ? (
                      <Icon name="check" className="text-git-added" />
                    ) : undefined
                  }
                  disabled={
                    !!syncBusy ||
                    !currentInfo ||
                    (needsBranch && (repository.detached || !!repository.operation))
                  }
                  onClick={() => void sync(kind).catch(report)}
                >
                  {label}
                </LoadingButton>
              ))}
              <GitCommitDialog
                key={`${root}:${repository.path}`}
                repository={repository}
                workspace={root}
              />
            </div>
            {repository.operation && (
              <div
                className={`git-operation-banner flex gap-2 items-center py-[7px] px-3 flex-wrap text-[12px] bg-warning-background ${gitStyles["git-operation-banner"]}`}
              >
                <span>{repository.operation} in progress</span>
                {repository.operation !== "other" && (
                  <div className="actions flex items-center gap-[2px] shrink-0">
                    <button
                      className={`${actionButtonClass} compact`}
                      disabled={!!busy}
                      onClick={() =>
                        void runGitOperation(repository.path, {
                          kind: "continue",
                        }).catch(report)
                      }
                    >
                      Continue
                    </button>
                    <button
                      className={`${actionButtonClass} compact`}
                      disabled={!!busy}
                      onClick={() =>
                        void runGitOperation(repository.path, {
                          kind: "abort",
                        }).catch(report)
                      }
                    >
                      Abort
                    </button>
                  </div>
                )}
              </div>
            )}
            {tab === "changes" && (
              <div
                id="git-panel-changes"
                role="tabpanel"
                aria-labelledby="git-tab-changes"
                className="git-panel-content overflow-auto flex-1 min-h-0 pb-[18px]"
              >
                <GitChangePanes
                  key={`${git.session}:${repository.path}`}
                  repository={repository}
                  tree={layout === "tree"}
                  busy={!!busy}
                />
              </div>
            )}
            {tab === "history" && (
              <GitHistoryPanel
                key={JSON.stringify([
                  root,
                  git.session,
                  repository.path,
                  repository.branch,
                  repository.detached,
                ])}
                repository={repository}
                root={root}
                session={git.session}
                infoVersion={infoVersion}
                active={active}
                busy={!!busy}
              />
            )}
            {tab === "info" && (
              <div
                id="git-panel-info"
                role="tabpanel"
                aria-labelledby="git-tab-info"
                className={`git-panel-content overflow-auto flex-1 min-h-0 pb-[18px] git-info text-[12px] ${gitStyles["git-info"]}`}
              >
                <h3>Remotes</h3>
                {info?.remotes.length === 0 && (
                  <p className="muted text-muted">No remotes configured.</p>
                )}
                {info?.remotes.map((r) => (
                  <div
                    key={r.name}
                    className={`git-info-field flex flex-col gap-[3px] ${gitStyles["git-info-field"]}`}
                  >
                    <GitRemoteAddress remote={r.name} kind="Fetch" address={r.fetch} />
                    {r.push !== r.fetch && (
                      <GitRemoteAddress remote={r.name} kind="Push" address={r.push} />
                    )}
                  </div>
                ))}
                <div
                  className={`git-section-heading flex shrink-0 items-center min-h-7 bg-sidebar ${gitStyles["git-section-heading"]}`}
                >
                  <h3>Branches</h3>
                  <div className="flex flex-1 min-w-0 items-center justify-end gap-1 ml-2">
                    {branchSearchControl}
                    <IconButton
                      icon="add"
                      label="Create Branch"
                      disabled={branchDisabled}
                      onClick={() => void branchAction(() => createBranch(repository.path))}
                    />
                  </div>
                </div>
                {!info && (
                  <p className="muted text-muted" role="status">
                    Loading branches…
                  </p>
                )}
                {info && branchQuery && visibleBranches.length === 0 && (
                  <p className="muted text-muted" role="status">
                    No matching branches.
                  </p>
                )}
                {info &&
                  visibleBranches.map((b, index) => {
                    const branchKey = `${repository.path}:${b.remote}:${b.name}`;
                    const pinned = pinnedBranchSet.has(branchReference(b));
                    const pinnedEnd =
                      pinned &&
                      pinnedVisibleCount > 0 &&
                      pinnedVisibleCount < visibleBranches.length &&
                      index === pinnedVisibleCount - 1;
                    return (
                      <GitBranchRow
                        key={`${b.remote}:${b.name}`}
                        branch={b}
                        branches={info.branches}
                        pinned={pinned}
                        pinnedEnd={pinnedEnd}
                        branchDisabled={branchDisabled}
                        switching={switchingBranch === branchKey}
                        onSwitch={() =>
                          void branchAction(
                            () => switchBranch(repository.path, b, chooseBranch),
                            branchKey,
                          )
                        }
                        onCreate={() => void branchAction(() => createBranch(repository.path, b))}
                        onDelete={() =>
                          void branchAction(async () => {
                            if (
                              await runGitOperation(repository.path, {
                                kind: "deleteBranch",
                                branch: b.name,
                              })
                            ) {
                              unpinBranch(repository.path, b);
                            }
                          })
                        }
                        onTogglePin={() => togglePinnedBranch(repository.path, b)}
                      />
                    );
                  })}
              </div>
            )}
          </>
        );
      }
    }
    return content;
  }
  const content = renderGitContent();
  return (
    <section
      className={`view flex flex-col h-full min-h-0 overflow-hidden search-view text-[15px] bg-sidebar text-foreground ${searchStyles["search-view"]} git-view min-h-0 overflow-hidden ${gitStyles["git-view"]}`}
      aria-label="Source Control"
    >
      <div
        className={`view-title h-[35px] min-h-[35px] flex items-center justify-between text-[11px] ${workbenchStyles["view-title"]}`}
      >
        <span>Source Control</span>
        <div className="actions flex items-center gap-[2px] shrink-0">
          <IconButton
            icon="refresh"
            label="Refresh Source Control"
            disabled={refreshing || !!busy}
            onClick={() => void refresh()}
          />
          <IconButton
            icon={layout === "list" ? "list-tree" : "list-flat"}
            label={layout === "list" ? "View as Tree" : "View as List"}
            onClick={() => {
              setApp({ gitLayout: layout === "list" ? "tree" : "list" });
              scheduleBackup();
            }}
          />
        </div>
      </div>
      {content}
      <span className="sr-only" role="status" aria-live="polite">
        {syncSuccess &&
          `${syncSuccess === "pullRebase" ? "Pull (Rebase)" : syncSuccess.charAt(0).toUpperCase() + syncSuccess.slice(1)} completed successfully.`}
      </span>
      {git.warnings.length > 0 && (
        <button
          className={`inline-warning py-[5px] px-[18px] leading-[18px] m-0 text-[12px] text-warning ${workbenchStyles["inline-warning"]}`}
          onClick={() => notify(git.warnings.join("\n"))}
        >
          {git.warnings.length} Git warning(s)
        </button>
      )}
    </section>
  );
}

function GitChangePanes({
  repository,
  tree,
  busy,
}: Readonly<{
  repository: GitRepository;
  tree: boolean;
  busy: boolean;
}>) {
  const grouped = useMemo(() => groupChanges(repository.changes), [repository.changes]);
  const activeDiff = useApp((state) => {
    const active = state.groups.find((group) => group.id === state.activeGroup)?.active;
    const diff = active ? state.docs[active]?.gitDiff : undefined;
    return diff &&
      diff.repository === repository.path &&
      state.root &&
      normalize(diff.workspace) === normalize(state.root)
      ? diff
      : undefined;
  });
  const host = useRef<HTMLDivElement>(null);
  const layout = useRef<AllotmentHandle>(null);
  const weights = useRef<PaneWeights>({});
  const sizes = useRef<number[]>([]);
  const appliedSizes = useRef<number[]>([]);
  const [height, setHeight] = useState(0);
  const [collapsed, setCollapsed] = useState<Partial<Record<ChangeGroup, boolean>>>({});
  const [actions, setActions] = useState<Partial<Record<ChangeGroup, boolean>>>({});
  const onActionsChange = useCallback((kind: ChangeGroup, visible: boolean) => {
    setActions((previous) =>
      previous[kind] === visible ? previous : { ...previous, [kind]: visible },
    );
  }, []);
  const panes = useMemo(
    () =>
      groups
        .filter(([kind]) => grouped[kind].length > 0)
        .map(([kind, title]) => {
          let minimum;
          if (collapsed[kind]) {
            minimum = 28;
          } else {
            if (actions[kind]) {
              minimum = 82;
            } else {
              minimum = 54;
            }
          }
          return {
            kind,
            title,
            count: grouped[kind].length,
            expanded: !collapsed[kind],
            minimum: minimum,
          };
        }),
    [grouped, collapsed, actions],
  );
  const minimum = panes.reduce((sum, pane) => sum + pane.minimum, 0);
  useLayoutEffect(() => {
    const element = host.current;
    if (!element) {
      return;
    }
    const observer = new ResizeObserver(() => setHeight(element.clientHeight));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    weights.current = addPaneWeights(panes, weights.current);
    const next = changePaneSizes(panes, weights.current, height);
    if (!layout.current) {
      appliedSizes.current = [];
      return;
    }
    if (
      next.length !== appliedSizes.current.length ||
      next.some((size, index) => size !== appliedSizes.current[index])
    ) {
      appliedSizes.current = next;
      layout.current.resize(next);
    }
  }, [panes, height]);
  return (
    <div
      ref={host}
      className={`git-change-panes flex-1 min-h-0 ${gitStyles["git-change-panes"]}`}
      style={{ "--git-panes-min-height": `${minimum}px` } as CSSProperties}
    >
      {panes.length ? (
        <PaneLayout
          ref={layout}
          vertical
          label="Git change group height"
          defaultSizes={panes.map((pane) => pane.count)}
          onChange={(next) => {
            sizes.current = next;
          }}
          onCommit={() => {
            weights.current = resizedPaneWeights(panes, weights.current, sizes.current);
            appliedSizes.current = changePaneSizes(panes, weights.current, height);
          }}
        >
          {panes.map((pane) => (
            <Allotment.Pane
              key={pane.kind}
              minSize={pane.minimum}
              maxSize={pane.expanded ? Infinity : 28}
            >
              <GitChangeSection
                repository={repository}
                kind={pane.kind}
                title={pane.title}
                changes={grouped[pane.kind]}
                activeDiff={activeDiff}
                tree={tree}
                busy={busy}
                expanded={pane.expanded}
                onToggle={() =>
                  setCollapsed((previous) => ({ ...previous, [pane.kind]: !previous[pane.kind] }))
                }
                onActionsChange={onActionsChange}
              />
            </Allotment.Pane>
          ))}
        </PaneLayout>
      ) : (
        <div
          className={`git-empty py-[25px] px-[14px] text-center text-muted text-[12px] ${gitStyles["git-empty"]}`}
        >
          <Icon name="check" />
          <p>No changes.</p>
        </div>
      )}
    </div>
  );
}

function GitChangeSection({
  repository,
  kind,
  title,
  changes,
  activeDiff,
  tree,
  busy,
  expanded,
  onToggle,
  onActionsChange,
}: Readonly<{
  repository: GitRepository;
  kind: ChangeGroup;
  title: string;
  changes: GitChange[];
  activeDiff: GitDiffResource | undefined;
  tree: boolean;
  busy: boolean;
  expanded: boolean;
  onToggle: () => void;
  onActionsChange: (kind: ChangeGroup, visible: boolean) => void;
}>) {
  const staged = kind === "staged";
  const activeDiffPath =
    activeDiff?.staged === staged && activeDiff.conflicted === (kind === "conflicts")
      ? activeDiff.path
      : undefined;
  const run = (action: "stage" | "unstage" | "discard", files = changes) =>
    runGitOperation(
      repository.path,
      action === "discard"
        ? {
            kind: action,
            files: files.map(({ path, stamp }) => ({ path, stamp })),
          }
        : { kind: action, paths: changePaths(files) },
    ).catch(report);
  return (
    <section
      className={`git-change-section flex flex-col min-h-7 h-full overflow-hidden ${gitStyles["git-change-section"]}`}
      aria-label={title}
    >
      <div
        className={`git-section-heading flex shrink-0 items-center min-h-7 bg-sidebar ${gitStyles["git-section-heading"]}`}
      >
        <button
          className={`git-section-toggle flex items-center gap-[5px] flex-1 min-w-0 text-left h-7 text-[12px] font-semibold ${gitStyles["git-section-toggle"]}`}
          aria-expanded={expanded}
          onClick={onToggle}
        >
          <Icon name={expanded ? "chevron-down" : "chevron-right"} />
          <span>{title}</span>
          <span className="git-count text-[11px] rounded-[10px] bg-badge py-0 px-[6px] min-w-[19px] text-center font-normal">
            {changes.length}
          </span>
        </button>
        <div className="actions flex items-center gap-[2px] shrink-0">
          {kind !== "conflicts" && !staged && (
            <IconButton
              icon="discard"
              label={`Discard All ${title}`}
              disabled={busy}
              onClick={() => void run("discard")}
            />
          )}
          <IconButton
            icon={staged ? "remove" : "add"}
            label={staged ? "Unstage All Changes" : `Stage All ${title}`}
            disabled={busy}
            onClick={() => void run(staged ? "unstage" : "stage")}
          />
        </div>
      </div>
      {expanded &&
        (tree ? (
          <GitChangesTree
            repository={repository.path}
            kind={kind}
            changes={changes}
            activeDiffPath={activeDiffPath}
            busy={busy}
            run={run}
            onActionsChange={onActionsChange}
          />
        ) : (
          <GitChangesList
            repository={repository.path}
            kind={kind}
            changes={changes}
            activeDiffPath={activeDiffPath}
            busy={busy}
            run={run}
            onActionsChange={onActionsChange}
          />
        ))}
    </section>
  );
}

type ChangesProps = {
  repository: string;
  kind: ChangeGroup;
  changes: GitChange[];
  activeDiffPath: string | undefined;
  busy: boolean;
  run: (action: "stage" | "unstage" | "discard", files?: GitChange[]) => Promise<unknown>;
  onActionsChange: (kind: ChangeGroup, visible: boolean) => void;
};
type ChangeActionProps = Pick<ChangesProps, "repository" | "kind" | "busy" | "run">;

function FileActions({
  repository,
  change,
  kind,
  busy,
  run,
}: ChangeActionProps & { change: GitChange }) {
  return (
    <div
      className="actions flex items-center gap-[2px] shrink-0 git-file-actions"
      onClick={(e) => e.stopPropagation()}
    >
      <IconButton
        icon="go-to-file"
        label={`Open Source ${change.path}`}
        disabled={kind !== "staged" && change.worktreeStatus === "deleted"}
        onClick={() => void openGitSource(repository, change.path).catch(report)}
      />
      {kind !== "staged" && kind !== "conflicts" && (
        <IconButton
          icon="discard"
          label={`Discard ${change.path}`}
          disabled={busy}
          onClick={() => void run("discard", [change])}
        />
      )}
      <IconButton
        icon={kind === "staged" ? "remove" : "add"}
        label={`${kind === "staged" ? "Unstage" : "Stage"} ${change.path}`}
        disabled={busy}
        onClick={() => void run(kind === "staged" ? "unstage" : "stage", [change])}
      />
    </div>
  );
}

function GitSelectionActions({
  repository,
  kind,
  busy,
  run,
  onActionsChange,
  files,
  selectedPath,
}: ChangeActionProps &
  Pick<ChangesProps, "onActionsChange"> & {
    files: GitChange[];
    selectedPath?: string;
  }) {
  useLayoutEffect(() => {
    onActionsChange(kind, true);
    return () => onActionsChange(kind, false);
  }, [kind, onActionsChange]);
  const summary =
    selectedPath ?? `${files.length} ${files.length === 1 ? "file" : "files"} selected`;
  return (
    <div className="git-selection-actions flex shrink-0 items-center gap-[5px] px-2 py-[2px] text-[11px] text-muted">
      <span className="min-w-0 flex-1 truncate" title={summary} aria-live="polite">
        {summary}
      </span>
      <div className="actions flex items-center gap-[2px] shrink-0">
        {selectedPath && !selectedPath.endsWith("/") && (
          <IconButton
            icon="go-to-file"
            label={`Open Source ${selectedPath}`}
            onClick={() => void openGitSource(repository, selectedPath).catch(report)}
          />
        )}
        {kind !== "staged" && kind !== "conflicts" && (
          <IconButton
            icon="discard"
            label={`Discard ${selectedPath ?? "Selected"}`}
            disabled={busy}
            onClick={() => void run("discard", files)}
          />
        )}
        <IconButton
          icon={kind === "staged" ? "remove" : "add"}
          label={`${kind === "staged" ? "Unstage" : "Stage"} ${selectedPath ?? "Selected"}`}
          disabled={busy}
          onClick={() => void run(kind === "staged" ? "unstage" : "stage", files)}
        />
      </div>
    </div>
  );
}

function GitChangesList(props: Readonly<ChangesProps>) {
  const { changes, repository, kind, activeDiffPath } = props;
  const host = useRef<HTMLDivElement>(null);
  const [scroll, setScroll] = useState(0);
  const [height, setHeight] = useState(260);
  const [cursorIndex, setCursorIndex] = useState(0);
  const [selectedPaths, setSelectedPaths] = useState<ReadonlySet<string>>(() => new Set());
  const selectedFiles = filesForSelection(changes, selectedPaths);
  const range = visibleRange(changes.length, scroll, height);
  useEffect(() => {
    const element = host.current;
    if (!element) {
      return;
    }
    const observer = new ResizeObserver(() => setHeight(element.clientHeight));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    setCursorIndex((index) => Math.min(index, changes.length - 1));
  }, [changes.length]);
  useEffect(() => {
    if (selectedPaths.size !== selectedFiles.length) {
      setSelectedPaths(new Set(selectedFiles.map(({ path }) => path)));
    }
  }, [selectedPaths, selectedFiles]);
  function toggleSelection(path: string) {
    setSelectedPaths((previous) => {
      const next = new Set(previous);
      if (!next.delete(path)) {
        next.add(path);
      }
      return next;
    });
  }
  const list = (
    <div
      ref={host}
      className={`git-changes-list flex-1 relative overflow-auto min-h-[26px] outline-none ${gitStyles["git-changes-list"]}`}
      role="listbox"
      aria-label={`${kind} files`}
      aria-multiselectable="true"
      tabIndex={0}
      aria-activedescendant={`git-${kind}-row-${cursorIndex}`}
      onScroll={(e) => setScroll(e.currentTarget.scrollTop)}
      onKeyDown={(e) => {
        if (e.target !== e.currentTarget) {
          return;
        }
        if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          const index = Math.max(
            0,
            Math.min(changes.length - 1, cursorIndex + (e.key === "ArrowDown" ? 1 : -1)),
          );
          setCursorIndex(index);
          const top = host.current?.scrollTop ?? 0;
          if (index * 26 < top) {
            host.current?.scrollTo({ top: index * 26 });
          } else if ((index + 1) * 26 > top + height) {
            host.current?.scrollTo({ top: (index + 1) * 26 - height });
          }
        }
        const change = changes[cursorIndex];
        if (change && (e.ctrlKey || e.metaKey) && e.key === " ") {
          e.preventDefault();
          if (!e.repeat) {
            toggleSelection(change.path);
          }
        }
        if (e.key === "Enter" && change) {
          e.preventDefault();
          void openGitDiff(repository, change, kind === "staged", true).catch(report);
        }
      }}
    >
      <div className="relative" style={{ height: changes.length * 26 }}>
        {changes.slice(range.first, range.end).map((change, offset) => {
          const index = range.first + offset;
          let status;
          if (kind === "conflicts") {
            status = "!";
          } else {
            let statusPart1;
            if (kind === "staged") {
              statusPart1 = change.indexStatus;
            } else {
              statusPart1 = change.worktreeStatus;
            }
            status = statusPart1?.slice(0, 1).toUpperCase();
          }

          const statusClass = gitStatusClass(status);
          return (
            <div
              key={change.path}
              id={`git-${kind}-row-${index}`}
              className={`git-file-row absolute left-0 right-0 flex items-center gap-[6px] h-[26px] cursor-pointer text-[13px] ${gitStyles["git-file-row"]}`}
              role="option"
              aria-selected={selectedPaths.has(change.path)}
              aria-label={change.path}
              title={change.oldPath ? `${change.oldPath} → ${change.path}` : change.path}
              data-active-diff={change.path === activeDiffPath || undefined}
              data-keyboard-cursor={cursorIndex === index || undefined}
              data-git-path={change.path}
              style={{ top: index * 26 }}
              onClick={(e) => {
                setCursorIndex(index);
                host.current?.focus();
                if (e.ctrlKey || e.metaKey) {
                  toggleSelection(change.path);
                  return;
                }
                setSelectedPaths(new Set([change.path]));
                void openGitDiff(repository, change, kind === "staged").catch(report);
              }}
              onDoubleClick={(e) => {
                if (!e.ctrlKey && !e.metaKey) {
                  void openGitDiff(repository, change, kind === "staged", true).catch(report);
                }
              }}
            >
              <FileIcon path={change.path} />
              <span
                className={`git-file-name min-w-0 max-w-[70%] overflow-hidden text-ellipsis whitespace-nowrap ${gitStyles["git-file-name"]}${status === "D" ? " deleted" : ""}`}
              >
                {basename(change.path)}
              </span>
              <span className="git-file-directory flex-1 text-muted text-[11px] overflow-hidden text-ellipsis whitespace-nowrap">
                {change.path.includes("/")
                  ? change.path.slice(0, change.path.lastIndexOf("/"))
                  : ""}
              </span>
              <FileActions {...props} change={change} />
              <span
                className={`git-status ml-auto shrink-0 w-3 text-[12px] text-center git-status-${status} ${statusClass}`}
              >
                {status}
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
  return (
    <>
      {list}
      {selectedFiles.length > 1 && <GitSelectionActions {...props} files={selectedFiles} />}
    </>
  );
}

function GitChangesTree(props: Readonly<ChangesProps>) {
  const { changes, repository, kind, activeDiffPath } = props;
  const changeIndex = useMemo(() => new Map(changes.map((c) => [c.path, c])), [changes]);
  const latestIndex = useRef(changeIndex);
  latestIndex.current = changeIndex;
  const { model } = useFileTree({
    paths: changes.map((c) => c.path),
    initialExpansion: "open",
    flattenEmptyDirectories: false,
    itemHeight: 26,
    overscan: 8,
    search: false,
    icons: treeIcons,
    renderRowDecoration: ({ row }) => {
      const change = latestIndex.current.get(row.path);
      return change?.conflicted ? { text: "!", title: "Unmerged changes" } : null;
    },
    unsafeCSS: `
      ${sidebarScrollbarCSS}
      /* On blur, keep grouped selections visible while single selection follows the active diff. */
      :host(:not([data-multiple-selection]):not(:focus-within)) [data-item-selected="true"] {
        --trees-selected-bg: transparent;
        --trees-selected-fg: var(--trees-fg);
      }
      :host(:not([data-multiple-selection]):not(:focus-within)) [data-item-selected="true"]:hover {
        --trees-selected-bg: var(--trees-bg-muted);
      }
      :host([data-multiple-selection]) [data-item-selected="true"] {
        --trees-selected-bg: var(--lc-selection);
      }
    `,
  });
  const selectedPaths = useFileTreeSelection(model);
  const selectedFiles = filesForSelection(changes, new Set(selectedPaths));
  const highlightedPath =
    activeDiffPath && changeIndex.has(activeDiffPath) ? activeDiffPath : undefined;
  useLayoutEffect(() => {
    if (!highlightedPath) {
      return;
    }
    const style = document.createElement("style");
    const row = `[data-type="item"][data-item-path="${CSS.escape(highlightedPath)}"]`;
    // Style the matching virtual row without changing the tree selection used by file actions.
    style.textContent = `
      :host(:not([data-multiple-selection]):not(:focus-within)) ${row},
      ${row}:not([data-item-selected="true"]) {
        background-color: var(--lc-selection-inactive);
        --truncate-marker-background-overlay-color: var(--lc-selection-inactive);
      }
    `;
    const shadow = model.getFileTreeContainer()?.shadowRoot;
    let mountFrame: number | undefined;
    if (shadow) {
      shadow.append(style);
    } else {
      // On first render the React wrapper can mount the shadow root after this effect.
      mountFrame = requestAnimationFrame(() =>
        model.getFileTreeContainer()?.shadowRoot?.append(style),
      );
    }
    return () => {
      if (mountFrame !== undefined) {
        cancelAnimationFrame(mountFrame);
      }
      style.remove();
    };
  }, [model, highlightedPath]);
  const treePaths = useRef(changes.map((change) => change.path));
  useEffect(() => {
    const paths = changes.map((change) => change.path);
    if (
      paths.length !== treePaths.current.length ||
      paths.some((path, index) => path !== treePaths.current[index])
    ) {
      treePaths.current = paths;
      model.resetPaths(paths);
    }
    model.setGitStatus(
      changes.map((c) => ({
        path: c.path,
        status: (kind === "staged" ? c.indexStatus : c.worktreeStatus) ?? "modified",
      })) as GitStatusEntry[],
    );
  }, [model, changes, kind]);
  function open(event: Event, pinned = false) {
    const row = event
      .composedPath()
      .find(
        (target): target is HTMLElement =>
          target instanceof HTMLElement && target.hasAttribute("data-item-path"),
      );
    const path = row?.dataset.itemPath ?? model.getFocusedPath();
    const change = path ? changeIndex.get(path) : undefined;
    if (change) {
      void openGitDiff(repository, change, kind === "staged", pinned).catch(report);
    }
  }
  return (
    <div className="git-tree-group flex-1 flex flex-col min-h-[26px]">
      <FileTree
        model={model}
        className="git-file-tree flex-1 block min-h-[26px]"
        aria-label={`${kind} tree`}
        data-multiple-selection={selectedPaths.length > 1 || undefined}
        style={
          {
            ...themeToTreeStyles(treeTheme),
            "--trees-font-family-override": '"Segoe UI", sans-serif',
            "--trees-font-size-override": "13px",
          } as CSSProperties
        }
        onClick={(e) => {
          if (!e.ctrlKey && !e.metaKey && !e.shiftKey) {
            open(e.nativeEvent);
          }
        }}
        onDoubleClick={(e) => {
          if (!e.ctrlKey && !e.metaKey && !e.shiftKey) {
            open(e.nativeEvent, true);
          }
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            open(e.nativeEvent, true);
          }
        }}
      />
      {selectedFiles.length > 0 && (
        <GitSelectionActions
          {...props}
          files={selectedFiles}
          selectedPath={selectedPaths.length === 1 ? selectedPaths[0] : undefined}
        />
      )}
    </div>
  );
}
