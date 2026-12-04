import workbenchStyles from "../styles/workbench.module.css";
import { useEffect, useMemo, useState } from "react";
import { Popover } from "@base-ui/react/popover";
import { openUrl } from "@tauri-apps/plugin-opener";
import { commitWebUrl } from "../git/remotes";
import { call, desktop, errorMessage } from "../core/bridge";
import { models } from "../editor/documents";
import { blameAge, blameRange, blameRepository, createBlameLoader } from "../git/lineBlame";
import { useApp } from "../store/store";
import type {
  BlameResult,
  BlameTask,
  Doc,
  GitBlameCommit,
  GitCommitDetails,
  GitFileBlame,
  GitInfo,
} from "../types/types";
import { actionButtonClass, Icon, IconButton } from "./ui";

export function GitLineStatus({ doc }: Readonly<{ doc?: Doc }>) {
  const root = useApp((s) => s.root);
  const snapshot = useApp((s) => s.gitState);
  const activeGroup = useApp((s) => s.activeGroup);
  const line = useApp((s) => s.cursor.line);
  const [result, setResult] = useState<BlameResult>(null);
  const [now, setNow] = useState(Date.now);
  const loader = useMemo(() => createBlameLoader(setResult), []);
  const task = useMemo<BlameTask | null>(() => {
    if (!doc) {
      return null;
    }
    const file = doc.path && blameRepository(doc.path, snapshot.repositories ?? []);
    if (
      !root ||
      snapshot.root !== root ||
      snapshot.session === null ||
      !file ||
      doc.deleted ||
      doc.large
    ) {
      return null;
    }
    return {
      key: JSON.stringify([
        root,
        snapshot.session,
        file.repository.path,
        file.repository.branch,
        file.repository.detached,
        doc.id,
        doc.path,
        file.oldPath,
        activeGroup,
        doc.version,
        doc.revision,
        doc.encoding,
      ]),
      read: () => {
        const state = useApp.getState();
        const model = models.get(doc.id);
        // Read the version explicitly: React Compiler can otherwise stabilize
        // this task across edits to a document with the same path and encoding.
        if (
          !model ||
          model.isDisposed() ||
          state.activeGroup !== activeGroup ||
          state.docs[doc.id]?.version !== doc.version ||
          state.docs[doc.id]?.revision !== doc.revision ||
          model.getValueLength() > 20 * 1024 * 1024
        ) {
          return Promise.resolve(null);
        }
        return call<GitFileBlame | null>("git_blame_file", {
          expectedRoot: root,
          session: snapshot.session,
          repository: file.repository.path,
          path: file.path,
          oldPath: file.oldPath,
          contents: model.getValue(),
          encoding: doc.encoding,
        });
      },
    };
  }, [root, snapshot, doc, activeGroup]);
  useEffect(() => {
    loader.update(task);
  }, [loader, task]);
  useEffect(() => () => loader.update(null), [loader]);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);
  const current = result?.task.key === task?.key ? result : null;
  if (task && !current?.data && current?.task !== task) {
    return (
      <span
        className={`status-item ${workbenchStyles["status-item"]} git-line-status`}
        role="status"
      >
        <Icon name="loading" className="shrink-0 motion-safe:animate-spin" />
        <span className="truncate">Loading commit…</span>
      </span>
    );
  }
  const data = current?.data;
  const range = data && blameRange(data.ranges, line);
  const repository = doc?.path
    ? blameRepository(doc.path, snapshot.repositories ?? [])?.repository.path
    : null;
  if (!range || !root || snapshot.session === null || !repository || !doc) {
    return null;
  }
  const commit = range.commit ? data?.commits[range.commit] : undefined;
  if (range.commit && !commit) {
    return null;
  }
  const author = commit ? commit.author || "Unknown author" : "";
  const age = commit ? blameAge(commit.authorTime, now) : "";
  const label = commit ? `${author} (${age})` : "Uncommitted";
  return (
    <CommitStatus
      key={JSON.stringify([
        root,
        snapshot.session,
        repository,
        doc.id,
        doc.path,
        activeGroup,
        range.commit,
      ])}
      root={root}
      session={snapshot.session}
      repository={repository}
      sha={range.commit}
      commit={commit}
      label={label}
    />
  );
}

type CommitContext = { root: string; session: number; repository: string; sha: string };

function CommitStatus({
  root,
  session,
  repository,
  sha,
  commit,
  label,
}: Omit<CommitContext, "sha"> & {
  sha: string | null;
  commit?: GitBlameCommit;
  label: string;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger
        className={`status-item ${workbenchStyles["status-item"]} git-line-status ${workbenchStyles["git-line-status"]}`}
        aria-label={`Current line Git: ${label}, View commit details`}
      >
        <Icon name="git-commit" />
        <span className="git-line-label overflow-hidden text-ellipsis whitespace-nowrap">
          {label}
        </span>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner
          className="z-90"
          side="top"
          align="end"
          sideOffset={4}
          collisionPadding={8}
        >
          <Popover.Popup
            className={`workspace-popup flex items-start gap-3 w-[max-content] max-w-[min(560px,_calc(100vw_-_16px),_var(--available-width))] max-h-[var(--available-height)] overflow-y-auto p-2 bg-widget text-foreground border border-strong rounded-[4px] ${workbenchStyles["workspace-popup"]} block! w-[400px]! max-h-[min(420px,var(--available-height))]! p-[12px]! text-[12px] leading-[18px] select-text outline-none`}
            data-testid="git-commit-popup"
            initialFocus={false}
          >
            <Popover.Title className="sr-only">
              {sha ? "Commit Details" : "Uncommitted"}
            </Popover.Title>
            <Popover.Close
              render={
                <IconButton
                  icon="close"
                  label="Close Commit Details"
                  className="float-right ml-2"
                />
              }
            />
            {open &&
              (sha && commit ? (
                <CommitDetails
                  root={root}
                  session={session}
                  repository={repository}
                  sha={sha}
                  commit={commit}
                />
              ) : (
                <p>The current line is not included in the HEAD commit.</p>
              ))}
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}

function CommitDetails({
  root,
  session,
  repository,
  sha,
  commit,
}: CommitContext & { commit: GitBlameCommit }) {
  const [details, setDetails] = useState<GitCommitDetails | null>(null);
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [copyStatus, setCopyStatus] = useState("");
  const [commitUrl, setCommitUrl] = useState<string | null>(null);
  const [linkError, setLinkError] = useState("");
  useEffect(() => {
    let current = true;
    void call<GitInfo>("git_repository_info", {
      expectedRoot: root,
      session,
      repository,
    }).then(
      (info) => {
        if (current) {
          setCommitUrl(commitWebUrl(info, sha));
        }
      },
      (reason) => {
        if (current) {
          setLinkError(`Unable to load commit link: ${errorMessage(reason)}`);
        }
      },
    );
    return () => {
      current = false;
    };
  }, [root, session, repository, sha]);
  useEffect(() => {
    let current = true;
    void call<GitCommitDetails>("git_commit_details", {
      expectedRoot: root,
      session,
      repository,
      sha,
    }).then(
      (value) => {
        if (current) {
          setDetails(value);
        }
      },
      (reason) => {
        if (current) {
          setError(errorMessage(reason));
        }
      },
    );
    return () => {
      current = false;
    };
  }, [root, session, repository, sha, attempt]);
  async function copySha() {
    try {
      if (desktop) {
        await (await import("@tauri-apps/plugin-clipboard-manager")).writeText(sha);
      } else {
        await navigator.clipboard.writeText(sha);
      }
      setCopyStatus("SHA copied");
    } catch (reason) {
      setCopyStatus(`Copy failed: ${errorMessage(reason)}`);
    }
  }
  const time = new Date((details?.authorTime ?? commit.authorTime) * 1000);
  const validTime = Number.isFinite(time.getTime());
  return (
    <>
      <p className="mb-2 whitespace-pre-wrap [overflow-wrap:anywhere]">
        {details?.message ?? commit.summary}
      </p>
      <p className="[overflow-wrap:anywhere]">
        {details?.author || commit.author || "Unknown author"}
        {details?.authorEmail && <span> ({details.authorEmail})</span>}
      </p>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <time dateTime={validTime ? time.toISOString() : undefined}>
          {validTime ? time.toLocaleString() : "Unknown time"}
        </time>
        <span className="inline-flex shrink-0 items-center gap-1">
          {commitUrl ? (
            <a
              href={commitUrl}
              title={commitUrl}
              aria-label={`Open commit ${sha} in browser`}
              className="font-mono hover:underline focus-visible:underline"
              onClick={(event) => {
                event.preventDefault();
                setLinkError("");
                void openUrl(commitUrl).catch((reason) =>
                  setLinkError(`Unable to open commit: ${errorMessage(reason)}`),
                );
              }}
            >
              {sha.slice(0, 8)}
            </a>
          ) : (
            <code className="font-mono" title={sha}>
              {sha.slice(0, 8)}
            </code>
          )}
          <IconButton
            icon={copyStatus === "SHA copied" ? "check" : "copy"}
            label="Copy SHA"
            title={copyStatus || "Copy SHA"}
            className="h-[20px]! w-[20px]! p-0!"
            onClick={() => void copySha()}
          />
        </span>
      </div>
      {linkError && (
        <p role="alert" className="mt-1 [overflow-wrap:anywhere]">
          {linkError}
        </p>
      )}
      <p
        className={
          copyStatus.startsWith("Copy failed") ? "mt-1 [overflow-wrap:anywhere]" : "sr-only"
        }
        role="status"
      >
        {copyStatus}
      </p>
      {!details && !error && (
        <p className="mt-3" role="status">
          Loading full commit details…
        </p>
      )}
      {error && (
        <div className="mt-3">
          <p role="alert" className="whitespace-pre-wrap [overflow-wrap:anywhere]">
            Unable to load commit details: {error}
          </p>
          <button
            type="button"
            className={`${actionButtonClass} subtle compact mt-2`}
            onClick={() => {
              setError("");
              setAttempt((value) => value + 1);
            }}
          >
            Retry
          </button>
        </div>
      )}
    </>
  );
}
