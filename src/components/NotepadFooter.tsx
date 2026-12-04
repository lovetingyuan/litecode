import notepadStyles from "../styles/notepad.module.css";
import workbenchStyles from "../styles/workbench.module.css";
import { Menu } from "@base-ui/react/menu";
import { NOTEPAD_EOLS } from "../notepad/eol";
import { NOTEPAD_FORMATS, resolveFormat } from "../notepad/formats";
import { changeNoteEol, changeNoteFormat, toggleNotepadWordWrap } from "../notepad/runtime";
import { useNotepad } from "../notepad/state";
import { runNotepadAction } from "../notepad/actions";
import type { NoteMeta } from "../types/notepad";
import { Icon } from "./ui";

type NotepadFooterProps = Readonly<{
  activeNote: NoteMeta;
  showPreview: boolean;
}>;

export function NotepadFooter({ activeNote, showPreview }: NotepadFooterProps) {
  const wordWrap = useNotepad((s) => s.wordWrap);
  const saving = useNotepad((s) => s.saving);
  const cursor = useNotepad((s) => s.cursor);
  const stats = useNotepad((s) => s.stats);
  const eol = useNotepad((s) => s.eol);

  const currentFormat = resolveFormat(activeNote.format);

  return (
    <div
      className={`notepad-footer h-[24px] min-h-[24px] flex items-center justify-between px-2 bg-sidebar border-t border-t-panel text-[12px] text-muted select-none ${notepadStyles["notepad-footer"]}`}
    >
      <div className="flex items-center gap-3 min-w-0 overflow-hidden">
        {!showPreview && (
          <span className="whitespace-nowrap">
            Ln {cursor.line}, Col {cursor.column}
            {cursor.selected > 0 ? ` (${cursor.selected} selected)` : ""}
          </span>
        )}
        <span className="whitespace-nowrap">
          {stats.words} {stats.words === 1 ? "word" : "words"} · {stats.chars}{" "}
          {stats.chars === 1 ? "char" : "chars"} · {stats.lines}{" "}
          {stats.lines === 1 ? "line" : "lines"}
        </span>
      </div>
      <div className="flex items-center h-full shrink-0">
        <span className="inline-flex items-center gap-1 px-2 text-[11px]" role="status">
          <Icon name={saving ? "loading" : "check"} className={saving ? "animate-spin" : ""} />
          {saving ? "Saving…" : "Synced"}
        </span>
        <button type="button" title="Toggle Word Wrap (Alt+Z)" onClick={toggleNotepadWordWrap}>
          Wrap: {wordWrap ? "On" : "Off"}
        </button>
        <Menu.Root>
          <Menu.Trigger
            title="Select End of Line Sequence"
            aria-label={`End of Line Sequence: ${eol}`}
          >
            <span>{eol}</span>
          </Menu.Trigger>
          <Menu.Portal>
            <Menu.Positioner className="z-90" side="top" align="end" sideOffset={4}>
              <Menu.Popup
                className={`context-menu bg-editor text-foreground p-1 border border-strong rounded-[5px] min-w-[120px] z-[90] ${workbenchStyles["context-menu"]}`}
              >
                {NOTEPAD_EOLS.map((item) => (
                  <Menu.Item
                    key={item.id}
                    onClick={() => runNotepadAction(changeNoteEol(activeNote.id, item.id))}
                  >
                    <span>{item.label}</span>
                    {item.id === eol && <Icon name="check" />}
                  </Menu.Item>
                ))}
              </Menu.Popup>
            </Menu.Positioner>
          </Menu.Portal>
        </Menu.Root>
        <Menu.Root>
          <Menu.Trigger
            title="Change Note Format"
            aria-label={`Format: ${currentFormat.label} (.${currentFormat.id})`}
          >
            <span>
              {currentFormat.label} (.{currentFormat.id})
            </span>
            <Icon name="chevron-down" />
          </Menu.Trigger>
          <Menu.Portal>
            <Menu.Positioner className="z-90" side="top" align="end" sideOffset={4}>
              <Menu.Popup
                className={`context-menu bg-editor text-foreground p-1 border border-strong rounded-[5px] min-w-[210px] z-[90] ${workbenchStyles["context-menu"]} ${notepadStyles["notepad-format-menu"]}`}
              >
                {NOTEPAD_FORMATS.map((fmt) => (
                  <Menu.Item
                    key={fmt.id}
                    onClick={() => runNotepadAction(changeNoteFormat(activeNote.id, fmt.id))}
                  >
                    <span>
                      {fmt.label} (.{fmt.id})
                    </span>
                    {fmt.id === currentFormat.id && <Icon name="check" />}
                  </Menu.Item>
                ))}
              </Menu.Popup>
            </Menu.Positioner>
          </Menu.Portal>
        </Menu.Root>
      </div>
    </div>
  );
}
