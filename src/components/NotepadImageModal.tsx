import workbenchStyles from "../styles/workbench.module.css";
import notepadStyles from "../styles/notepad.module.css";
import { Dialog } from "@base-ui/react/dialog";
import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { errorMessage } from "../core/bridge";
import { savePastedImage } from "../notepad/pastedImage";
import { notify } from "../store/store";
import type { PastedImage } from "../types/notepad";
import { clampScale, formatFileSize, stepScale } from "../utils/media";
import { actionButtonClass, Icon, IconButton } from "./ui";

type Dimensions = { width: number; height: number };

type NotepadImageModalProps = Readonly<{
  image: PastedImage | null;
  onClose: () => void;
}>;

function formatImageMeta(image: PastedImage | null, natural: Dimensions | null): string {
  if (!image) {
    return "";
  }
  const parts = [image.formatLabel];
  if (natural) {
    parts.push(`${natural.width} × ${natural.height}`);
  }
  parts.push(formatFileSize(image.size));
  return parts.join(" · ");
}

function computeFittedScale(natural: Dimensions | null, viewport: Dimensions): number {
  if (!natural || viewport.width <= 0 || viewport.height <= 0) {
    return 1;
  }
  return Math.min(
    1,
    Math.max(1, viewport.width - 32) / natural.width,
    Math.max(1, viewport.height - 32) / natural.height,
  );
}

type NotepadImageStageProps = Readonly<{
  image: PastedImage | null;
  objectUrl: string | null;
  natural: Dimensions | null;
  viewport: Dimensions;
  scale: "fit" | number;
  actual: number;
  loadError: boolean;
  onStageRef: (element: HTMLDivElement | null) => void;
  onToggleZoom: () => void;
  onLoaded: (size: Dimensions) => void;
  onError: () => void;
}>;

function NotepadImageStage({
  image,
  objectUrl,
  natural,
  viewport,
  scale,
  actual,
  loadError,
  onStageRef,
  onToggleZoom,
  onLoaded,
  onError,
}: NotepadImageStageProps) {
  const displayReady = !!natural && viewport.width > 0 && viewport.height > 0;
  const imgClassName = [
    actual >= 3 && notepadStyles["notepad-image-pixelated"],
    displayReady ? notepadStyles["notepad-image-sized"] : "max-w-full max-h-full",
    scale === "fit" ? "cursor-zoom-in" : "cursor-zoom-out",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div
      ref={onStageRef}
      className="flex-1 min-h-[220px] overflow-auto bg-editor"
      aria-label="Pasted image preview"
    >
      {loadError ? (
        <div
          className="w-full h-full flex flex-col items-center justify-center gap-2 p-8 text-center text-muted"
          role="alert"
        >
          <Icon name="warning" className="text-[32px]! text-warning" />
          <p className="m-0">Unable to display this image format.</p>
          <p className="m-0 text-[12px]">You can still save the pasted file to disk.</p>
        </div>
      ) : (
        <div
          className={`min-w-full min-h-full flex items-center justify-center p-4 ${notepadStyles["notepad-image-stage"]}`}
          style={
            displayReady
              ? {
                  width: Math.max(viewport.width, natural.width * actual + 32),
                  height: Math.max(viewport.height, natural.height * actual + 32),
                }
              : undefined
          }
        >
          {objectUrl && image && (
            <img
              src={objectUrl}
              alt={image.defaultFileName}
              draggable={false}
              className={imgClassName}
              style={
                displayReady
                  ? { width: natural.width * actual, height: natural.height * actual }
                  : undefined
              }
              onClick={onToggleZoom}
              onLoad={(event) => {
                const img = event.currentTarget;
                if (img.naturalWidth > 0 && img.naturalHeight > 0) {
                  onLoaded({ width: img.naturalWidth, height: img.naturalHeight });
                }
              }}
              onError={onError}
            />
          )}
        </div>
      )}
    </div>
  );
}

export function NotepadImageModal({ image, onClose }: NotepadImageModalProps) {
  const [objectUrl, setObjectUrl] = useState<string | null>(null);
  const [natural, setNatural] = useState<Dimensions | null>(null);
  const [viewport, setViewport] = useState<Dimensions>({ width: 0, height: 0 });
  const [scale, setScale] = useState<"fit" | number>("fit");
  const [loadError, setLoadError] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  const [stageHost, setStageHost] = useState<HTMLDivElement | null>(null);
  const saveButtonRef = useRef<HTMLButtonElement>(null);
  const savingRef = useRef(false);

  useEffect(() => {
    setNatural(null);
    setScale("fit");
    setLoadError(false);
    setSaveError(null);
    if (!image) {
      setObjectUrl(null);
      return;
    }
    const url = URL.createObjectURL(image.file);
    setObjectUrl(url);
    return () => {
      URL.revokeObjectURL(url);
    };
  }, [image]);

  const fitted = computeFittedScale(natural, viewport);
  const actual = scale === "fit" ? fitted : clampScale(scale);
  const zoomRef = useRef(actual);
  useLayoutEffect(() => {
    zoomRef.current = actual;
  }, [actual]);

  useEffect(() => {
    if (!stageHost) {
      return;
    }
    const observer = new ResizeObserver(([entry]) => {
      if (entry) {
        setViewport({ width: entry.contentRect.width, height: entry.contentRect.height });
      }
    });
    observer.observe(stageHost);
    const onWheel = (event: WheelEvent) => {
      if (!event.ctrlKey) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      setScale(clampScale(zoomRef.current * (event.deltaY > 0 ? 0.925 : 1.075)));
    };
    stageHost.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      observer.disconnect();
      stageHost.removeEventListener("wheel", onWheel);
    };
  }, [stageHost]);

  async function handleSave() {
    if (!image || savingRef.current) {
      return;
    }
    savingRef.current = true;
    setSaving(true);
    setSaveError(null);
    try {
      const savedPath = await savePastedImage(image, objectUrl ?? undefined);
      if (savedPath) {
        notify(`Saved image to ${savedPath}`);
        onClose();
      }
    } catch (error) {
      setSaveError(errorMessage(error, "Could not save image."));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }

  function zoom(direction: number) {
    setScale(stepScale(actual, direction));
  }

  function toggleFitOrActual() {
    if (scale !== "fit") {
      setScale("fit");
      return;
    }
    setScale(fitted < 0.999 ? 1 : 2);
  }

  function handleModalKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") {
      event.preventDefault();
      void handleSave();
      return;
    }
    if (event.key === "+" || event.key === "=") {
      event.preventDefault();
      zoom(1);
    } else if (event.key === "-") {
      event.preventDefault();
      zoom(-1);
    } else if (event.key === "0") {
      event.preventDefault();
      setScale("fit");
    }
  }

  const controlsDisabled = !natural || loadError;

  return (
    <Dialog.Root
      open={!!image}
      onOpenChange={(open) => {
        if (!open && !savingRef.current) {
          onClose();
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Backdrop className="modal-backdrop fixed inset-0 bg-backdrop z-[150]" />
        <Dialog.Popup
          data-block-external-drop=""
          initialFocus={saveButtonRef}
          aria-busy={saving || undefined}
          className={`modal-panel fixed top-[50%] left-[50%] bg-widget border border-strong rounded-[6px] z-[151] flex flex-col overflow-hidden ${workbenchStyles["modal-panel"]} ${notepadStyles["notepad-image-modal"]}`}
          onKeyDown={handleModalKeyDown}
        >
          <div className="flex items-center justify-between gap-3 px-4 py-2.5 border-b border-b-panel bg-sidebar shrink-0">
            <div className="flex items-baseline gap-3 min-w-0">
              <Dialog.Title className="text-[14px] font-semibold text-foreground-strong truncate">
                Pasted Image
              </Dialog.Title>
              <Dialog.Description className="text-[12px] text-muted whitespace-nowrap m-0">
                {formatImageMeta(image, natural)}
              </Dialog.Description>
            </div>
            <div className="flex items-center gap-1 shrink-0">
              <IconButton
                icon="zoom-out"
                label="Zoom Out (-)"
                disabled={controlsDisabled}
                onClick={() => zoom(-1)}
              />
              <button
                type="button"
                className="h-6 px-2 text-[12px] text-muted hover:text-foreground tabular-nums"
                title={scale === "fit" ? "Show Actual Size (100%)" : "Fit to Window (0)"}
                disabled={controlsDisabled}
                onClick={toggleFitOrActual}
              >
                {natural ? `${Math.round(actual * 100)}%` : "Fit"}
              </button>
              <IconButton
                icon="zoom-in"
                label="Zoom In (+)"
                disabled={controlsDisabled}
                onClick={() => zoom(1)}
              />
              {scale !== "fit" && (
                <IconButton
                  icon="screen-normal"
                  label="Fit to Window (0)"
                  disabled={controlsDisabled}
                  onClick={() => setScale("fit")}
                />
              )}
              <IconButton icon="close" label="Close" disabled={saving} onClick={onClose} />
            </div>
          </div>

          <NotepadImageStage
            image={image}
            objectUrl={objectUrl}
            natural={natural}
            viewport={viewport}
            scale={scale}
            actual={actual}
            loadError={loadError}
            onStageRef={setStageHost}
            onToggleZoom={toggleFitOrActual}
            onLoaded={setNatural}
            onError={() => setLoadError(true)}
          />

          {saveError && (
            <p
              role="alert"
              className="m-0 px-4 py-2 text-[12px] text-error border-t border-t-panel bg-widget shrink-0"
            >
              {saveError}
            </p>
          )}

          <div className="flex items-center justify-between gap-3 px-4 py-3 border-t border-t-panel bg-sidebar shrink-0">
            <span
              className="text-[12px] text-muted truncate min-w-0"
              title={image?.defaultFileName}
            >
              {image?.defaultFileName}
            </span>
            <div className="flex items-center gap-2 shrink-0">
              <Dialog.Close className={actionButtonClass} disabled={saving}>
                Close
              </Dialog.Close>
              <button
                ref={saveButtonRef}
                type="button"
                className={`${actionButtonClass} primary bg-focus text-foreground-strong rounded-[2px] py-[5px] px-[14px] ${workbenchStyles["primary"]}`}
                disabled={!image || saving}
                aria-busy={saving || undefined}
                onClick={() => void handleSave()}
              >
                <Icon name={saving ? "loading" : "save"} className={saving ? "animate-spin" : ""} />
                {saving ? "Saving…" : "Save Image…"}
              </button>
            </div>
          </div>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
