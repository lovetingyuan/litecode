import { ask, input } from "../components/dialog";
import { desktop } from "../core/bridge";
import { notify, useApp } from "../store/store";
import type { GitInfo, GitRepository } from "../types/types";
import { gitContext, readGitInfo, runGitOperation, selectedRepository } from "./git";
import { branchReference, validateBranchName, type GitBranch } from "./branchName";

export { branchReference, type GitBranch };
type SwitchTarget =
  | { kind: "blocked"; reason: string }
  | { kind: "switch"; branch: string }
  | { kind: "choose"; branches: GitBranch[] }
  | { kind: "create"; name: string; start: string };

function compareBranchNames(a: string, b: string) {
  const aLower = a.toLowerCase();
  const bLower = b.toLowerCase();
  if (aLower !== bLower) {
    return aLower < bLower ? -1 : 1;
  }
  if (a !== b) {
    return a < b ? -1 : 1;
  }
  return 0;
}

function compareBranches(a: GitBranch, b: GitBranch, pinned?: ReadonlySet<string>) {
  if (pinned?.size) {
    const aPinned = pinned.has(branchReference(a));
    const bPinned = pinned.has(branchReference(b));
    if (aPinned !== bPinned) {
      return aPinned ? -1 : 1;
    }
  }
  if (a.remote !== b.remote) {
    return a.remote ? 1 : -1;
  }
  if (a.current !== b.current) {
    return a.current ? -1 : 1;
  }
  return compareBranchNames(a.name, b.name);
}

export function sortBranches(branches: readonly GitBranch[], pinned?: ReadonlySet<string>) {
  return [...branches].sort((a, b) => compareBranches(a, b, pinned));
}

export function branchSwitchTarget(branch: GitBranch, branches: GitBranch[]): SwitchTarget {
  const matches = branch.remote
    ? branches.filter((local) => !local.remote && local.upstream === branch.name)
    : [branch];
  if (matches.some((local) => local.current)) {
    return { kind: "blocked", reason: "Already on this branch" };
  }
  const available = matches.filter((local) => !local.worktree);
  if (matches.length && !available.length) {
    return { kind: "blocked", reason: "Branch is in use by another worktree" };
  }
  if (available.length > 1) {
    return { kind: "choose", branches: available };
  }
  if (available.length === 1) {
    return { kind: "switch", branch: available[0].name };
  }
  return {
    kind: "create",
    name: branch.name.slice(branch.name.indexOf("/") + 1),
    start: branchReference(branch),
  };
}

export function branchDifference(info: GitInfo | null, repository: GitRepository) {
  if (
    !info ||
    repository.detached ||
    info.detached ||
    !info.upstream ||
    info.branch !== repository.branch ||
    info.ahead === null ||
    info.behind === null
  ) {
    return null;
  }
  return { behind: info.behind, ahead: info.ahead };
}

// Dialogs and pickers may outlive their workspace or selected repository.
function branchContext(repository: string) {
  const context = gitContext(repository);
  return () => {
    const state = useApp.getState();
    const selected = selectedRepository();
    return (
      state.root === context.expectedRoot &&
      state.gitState.session === context.session &&
      selected?.path === repository &&
      !selected.operation &&
      !state.gitBusy[repository]
    );
  };
}

export async function createBranch(repository: string, source?: GitBranch) {
  const valid = branchContext(repository);
  if (!valid()) {
    return;
  }
  await input(source ? `New branch from ${source.name}` : "New branch name", "", {
    label: "Creating…",
    validate: validateBranchName,
    run: async (name) => {
      if (!valid()) {
        throw new Error("The repository changed. Refresh and try again.");
      }
      const info = await readGitInfo(repository);
      if (!valid() || info.operation) {
        throw new Error("The repository changed. Refresh and try again.");
      }
      if (source && !info.branches.some((b) => branchReference(b) === branchReference(source))) {
        throw new Error("The source branch no longer exists. Refresh and try again.");
      }
      if (
        !(await runGitOperation(repository, {
          kind: "createBranch",
          name,
          ...(source ? { start: branchReference(source) } : {}),
        }))
      ) {
        throw new Error("Unable to create branch. Check the Git error and try again.");
      }
    },
  });
}

function trackingBranch(branches: GitBranch[], name: string, upstream: string) {
  return branches.find(
    (branch) => !branch.remote && branch.name === name && branch.upstream === upstream,
  );
}

export async function switchBranch(
  repository: string,
  source: GitBranch,
  choose: (branches: GitBranch[]) => Promise<string | null>,
) {
  const valid = branchContext(repository);
  if (!valid()) {
    return;
  }
  if (
    (await ask("Switch branch?", `Switch to branch “${source.name}”?`, [
      "Switch Branch",
      "Cancel",
    ])) !== "Switch Branch" ||
    !valid()
  ) {
    return;
  }
  let info = await readGitInfo(repository);
  if (!valid() || info.operation) {
    return;
  }
  const branch = info.branches.find((b) => branchReference(b) === branchReference(source));
  if (!branch) {
    notify("The branch no longer exists. Refresh and try again.");
    return;
  }
  const target = branchSwitchTarget(branch, info.branches);
  if (target.kind === "blocked") {
    return;
  }
  if (target.kind === "switch") {
    await runGitOperation(repository, { kind: "switch", branch: target.branch });
    return;
  }
  async function chooseLocalBranch(branches: GitBranch[], branch: GitBranch) {
    const name = await choose(branches);
    if (!name || !valid()) {
      return;
    }
    info = await readGitInfo(repository);
    if (!valid() || info.operation) {
      return;
    }
    const local = trackingBranch(info.branches, name, branch.name);
    if (!local || branchSwitchTarget(local, info.branches).kind !== "switch") {
      return;
    }
    await runGitOperation(repository, { kind: "switch", branch: name });
  }
  if (target.kind === "choose") {
    return chooseLocalBranch(target.branches, branch);
  }
  const name = target.name;
  if (info.branches.some((b) => !b.remote && b.name === name)) {
    await input(`Local branch ${name} already exists. New branch from ${branch.name}`, "", {
      label: "Creating…",
      validate: validateBranchName,
      run: async (nextName) => {
        if (!valid()) {
          throw new Error("The repository changed. Refresh and try again.");
        }
        info = await readGitInfo(repository);
        if (!valid() || info.operation) {
          throw new Error("The repository changed. Refresh and try again.");
        }
        if (
          !(await runGitOperation(repository, {
            kind: "createBranch",
            name: nextName,
            start: target.start,
          }))
        ) {
          throw new Error("Unable to create branch. Check the Git error and try again.");
        }
      },
    });
    return;
  }
  await runGitOperation(repository, { kind: "createBranch", name, start: target.start });
}

export async function copyBranchName(branch: GitBranch) {
  if (desktop) {
    await (await import("@tauri-apps/plugin-clipboard-manager")).writeText(branch.name);
  } else {
    await navigator.clipboard.writeText(branch.name);
  }
  notify(`Copied branch name: ${branch.name}`);
}
