import { useEffect, useId, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { desktop } from "../core/bridge";
import { notifyError } from "../store/store";
import workbenchStyles from "../styles/workbench.module.css";
import { Icon, IconButton } from "./ui";

type NotificationToastProps = Readonly<{
  notice: string;
  details: string | null;
  link: string | null;
  openFolder: (() => void) | null;
  onDismiss: () => void;
}>;

const copyStateMeta: Record<
  "idle" | "copied" | "failed",
  { icon: string; label: string; className: string }
> = {
  idle: { icon: "copy", label: "Copy", className: "text-muted hover:text-foreground" },
  copied: { icon: "check", label: "Copied", className: "text-git-added" },
  failed: { icon: "error", label: "Copy failed", className: "text-error" },
};

export function NotificationToast({
  notice,
  details,
  link,
  openFolder,
  onDismiss,
}: NotificationToastProps) {
  const [expanded, setExpanded] = useState(false);
  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">("idle");
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const detailsId = useId();
  const copyMeta = copyStateMeta[copyState];

  useEffect(() => () => clearTimeout(copyTimerRef.current), []);

  async function copyDetails() {
    if (!details) {
      return;
    }
    try {
      if (desktop) {
        await (await import("@tauri-apps/plugin-clipboard-manager")).writeText(details);
      } else {
        await navigator.clipboard.writeText(details);
      }
      clearTimeout(copyTimerRef.current);
      setCopyState("copied");
      copyTimerRef.current = setTimeout(() => setCopyState("idle"), 1500);
    } catch {
      clearTimeout(copyTimerRef.current);
      setCopyState("failed");
      copyTimerRef.current = setTimeout(() => setCopyState("idle"), 2000);
    }
  }

  return (
    <div
      className={`notification fixed right-[18px] bottom-[38px] ${
        expanded ? "w-130" : "w-105"
      } max-w-[calc(100vw_-_36px)] bg-widget border border-strong rounded-[5px] z-[100] flex flex-col p-3 gap-2 ${workbenchStyles["notification"]}`}
      role="status"
    >
      <div className="flex items-start gap-[9px]">
        <Icon
          name={details ? "error" : "info"}
          className={`mt-[2px] ${details ? "text-error" : "text-link-hover"}`}
        />
        <p className="select-text flex-1 min-w-0 m-0 leading-[20px] whitespace-pre-wrap break-words">
          {notice}
          {openFolder && (
            <button
              type="button"
              className="icon-button ml-1 inline-flex size-5 items-center justify-center align-middle"
              onClick={openFolder}
              aria-label="Open in System File Manager"
              title="Open in System File Manager"
            >
              {/* Override the shared 16px icon size for the inline action. */}
              <Icon name="link-external" className="text-[12px]!" />
            </button>
          )}
          {details && (
            <button
              type="button"
              className="icon-button ml-1 inline-flex size-5 items-center justify-center align-middle text-subtle hover:text-foreground"
              onClick={() => setExpanded((value) => !value)}
              aria-expanded={expanded}
              aria-controls={detailsId}
              aria-label={expanded ? "Hide Error Details" : "Show Error Details"}
              title={expanded ? "Hide Error Details" : "Show Error Details"}
            >
              {/* Override the shared 16px icon size for the inline action. */}
              <Icon name={expanded ? "chevron-up" : "chevron-down"} className="text-[12px]!" />
            </button>
          )}
          {link &&
            [
              { label: "Homepage", url: "https://litecode.tingyuan.nz" },
              { label: "GitHub", url: link },
            ].map(({ label, url }) => (
              <span key={label}>
                {`\n${label}: `}
                <a
                  href={url}
                  onClick={(event) => {
                    event.preventDefault();
                    void openUrl(event.currentTarget.href).catch((error) => notifyError(error));
                  }}
                >
                  {url}
                </a>
              </span>
            ))}
        </p>
        <IconButton
          icon="close"
          label="Dismiss Notification"
          className="-mt-[3px]"
          onClick={onDismiss}
        />
      </div>
      {details && expanded && (
        <div
          id={detailsId}
          className="rounded-[4px] border border-panel bg-code-background overflow-hidden flex flex-col"
        >
          <div className="flex items-center justify-between gap-2 px-2.5 py-1 border-b border-panel bg-sidebar">
            <span className="text-[11px] font-medium text-muted">Error Details</span>
            <button
              type="button"
              className={`inline-flex items-center gap-1 px-1.5 py-0.5 text-[12px] leading-[16px] rounded-[3px] ${copyMeta.className}`}
              onClick={() => void copyDetails()}
              aria-label="Copy Error Details"
              title="Copy Error Details"
            >
              {/* Override the shared 16px icon size for the compact toolbar action. */}
              <Icon name={copyMeta.icon} className="text-[13px]!" />
              <span>{copyMeta.label}</span>
            </button>
          </div>
          <pre className="m-0 p-2.5 max-h-[240px] overflow-auto select-text font-mono text-[12px] leading-[18px] whitespace-pre-wrap break-words text-foreground">
            {details}
          </pre>
        </div>
      )}
    </div>
  );
}
