import notepadStyles from "../styles/notepad.module.css";
import { useEffect, useRef, useState, type ClipboardEvent } from "react";
import { monaco } from "../editor/monaco";
import { notify, useApp } from "../store/store";
import { eolSequenceFromModel, extractEditorClipboardText } from "../notepad/eol";
import { computeTextStats, displayNoteName } from "../notepad/formats";
import { notepadEditorOptions } from "../notepad/editorOptions";
import { extractPastedImage, MAX_PASTED_IMAGE_BYTES } from "../notepad/pastedImage";
import {
  createNote,
  ensureNoteContentLoaded,
  ensureNotepadModel,
  focusNotepadEditor,
  registerNotepadEditor,
  restoreNotepadViewState,
  saveNotepadViewState,
} from "../notepad/runtime";
import { isSyntaxHighlightEnabled, useNotepad } from "../notepad/state";
import { runNotepadAction } from "../notepad/actions";
import type { PastedImage } from "../types/notepad";
import { NotepadTabBar } from "./NotepadTabBar";
import { NotepadMarkdownPreview } from "./NotepadMarkdownPreview";
import { NotepadImageModal } from "./NotepadImageModal";
import { NotepadFooter } from "./NotepadFooter";
import { Icon } from "./ui";

export function NotepadEditor() {
  const notes = useNotepad((s) => s.notes);
  const activeId = useNotepad((s) => s.activeId);
  const contents = useNotepad((s) => s.contents);
  const wordWrap = useNotepad((s) => s.wordWrap);
  const syntaxHighlight = useNotepad((s) =>
    isSyntaxHighlightEnabled(s.syntaxHighlight, s.activeId),
  );
  const previewing = useNotepad((s) => (s.activeId ? !!s.markdownPreview[s.activeId] : false));
  const settings = useApp((s) => s.settings);

  const [pastedImage, setPastedImage] = useState<PastedImage | null>(null);
  const hostRef = useRef<HTMLDivElement>(null);
  const editorRef = useRef<monaco.editor.IStandaloneCodeEditor | null>(null);
  const previousIdRef = useRef<string | null>(null);
  const pendingClipboardTextRef = useRef<string | null>(null);

  const activeNote = activeId ? notes.find((n) => n.id === activeId) : undefined;
  const activeText = activeId ? (contents[activeId] ?? "") : "";
  const showPreview = !!activeNote && activeNote.format === "md" && previewing;

  function captureEditorClipboardText(event: ClipboardEvent<HTMLDivElement>) {
    pendingClipboardTextRef.current = null;
    if (event.target instanceof Element && event.target.closest(".find-widget")) {
      return;
    }
    const instance = editorRef.current;
    const model = instance?.getModel();
    const selections = instance?.getSelections();
    if (!instance || !model || !selections || model.getEOL() !== "\n") {
      return;
    }
    const emptySelectionClipboard = instance.getOption(
      monaco.editor.EditorOption.emptySelectionClipboard,
    );
    pendingClipboardTextRef.current = extractEditorClipboardText(
      model,
      selections,
      emptySelectionClipboard,
    );
  }

  function applyEditorClipboardPolicy(event: ClipboardEvent<HTMLDivElement>) {
    const lfText = pendingClipboardTextRef.current;
    pendingClipboardTextRef.current = null;
    if (lfText !== null) {
      event.clipboardData.setData("text/plain", lfText);
    }
    if (!syntaxHighlight) {
      event.clipboardData.clearData("text/html");
    }
  }

  function handleEditorPasteCapture(event: ClipboardEvent<HTMLDivElement>) {
    if (!activeNote) {
      return;
    }
    if (event.target instanceof Element && event.target.closest(".find-widget")) {
      return;
    }
    const image = extractPastedImage(event.clipboardData);
    if (!image) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (image.size > MAX_PASTED_IMAGE_BYTES) {
      notify("Pasted image exceeds the 100 MB size limit.");
      return;
    }
    setPastedImage(image);
  }

  useEffect(() => {
    if (!hostRef.current) {
      return;
    }
    const state = useNotepad.getState();
    const instance = monaco.editor.create(hostRef.current, {
      model: null,
      ...notepadEditorOptions(
        useApp.getState().settings,
        state.wordWrap,
        isSyntaxHighlightEnabled(state.syntaxHighlight, state.activeId),
      ),
    });
    editorRef.current = instance;
    registerNotepadEditor(instance);

    const selectionListener = instance.onDidChangeCursorSelection((event) => {
      const model = instance.getModel();
      useNotepad.setState({
        cursor: {
          line: event.selection.positionLineNumber,
          column: event.selection.positionColumn,
          selected: model?.getValueLengthInRange(event.selection) ?? 0,
        },
      });
    });

    return () => {
      const currentId = previousIdRef.current;
      if (currentId) {
        saveNotepadViewState(currentId, instance.saveViewState());
      }
      selectionListener.dispose();
      registerNotepadEditor(null);
      instance.dispose();
      editorRef.current = null;
      previousIdRef.current = null;
    };
  }, []);

  useEffect(() => {
    editorRef.current?.updateOptions(notepadEditorOptions(settings, wordWrap, syntaxHighlight));
  }, [settings, wordWrap, syntaxHighlight]);

  useEffect(() => {
    const instance = editorRef.current;
    if (!instance) {
      return;
    }
    if (previousIdRef.current && previousIdRef.current !== activeId) {
      saveNotepadViewState(previousIdRef.current, instance.saveViewState());
    }
    if (!activeNote || showPreview) {
      if (!activeNote) {
        instance.setModel(null);
      }
      previousIdRef.current = activeNote?.id ?? null;
      return;
    }

    let cancelled = false;
    const attach = (text: string) => {
      if (cancelled || editorRef.current !== instance) {
        return;
      }
      const model = ensureNotepadModel(activeNote.id, activeNote.format, text);
      if (instance.getModel() !== model) {
        instance.setModel(model);
        const saved = restoreNotepadViewState(activeNote.id);
        if (saved) {
          instance.restoreViewState(saved);
        }
      }
      const selection = instance.getSelection();
      useNotepad.setState({
        stats: computeTextStats(model.getValue()),
        eol: eolSequenceFromModel(model.getEOL()),
        ...(selection
          ? {
              cursor: {
                line: selection.positionLineNumber,
                column: selection.positionColumn,
                selected: model.getValueLengthInRange(selection),
              },
            }
          : {}),
      });
      previousIdRef.current = activeNote.id;
    };

    const cached = useNotepad.getState().contents[activeNote.id];
    if (cached !== undefined) {
      attach(cached);
    } else {
      runNotepadAction(
        ensureNoteContentLoaded(activeNote.id).then((loadedText) => {
          attach(loadedText);
        }),
      );
    }

    return () => {
      cancelled = true;
    };
  }, [activeId, activeNote, showPreview]);

  return (
    <div className="notepad-editor-pane flex flex-col flex-1 min-w-0 min-h-0 h-full bg-editor overflow-hidden">
      <NotepadTabBar activeNote={activeNote} />

      <div
        className="relative flex-1 flex min-w-0 min-h-0 overflow-hidden"
        onPasteCapture={handleEditorPasteCapture}
      >
        <div
          ref={hostRef}
          className={`flex-1 min-w-0 min-h-0 ${!activeNote || showPreview ? "hidden" : ""}`}
          onCopyCapture={captureEditorClipboardText}
          onCutCapture={captureEditorClipboardText}
          onCopy={applyEditorClipboardPolicy}
          onCut={applyEditorClipboardPolicy}
        />
        {showPreview && activeNote && (
          <NotepadMarkdownPreview
            title={displayNoteName(activeNote.title, activeNote.format)}
            text={activeText}
            syntaxHighlight={syntaxHighlight}
          />
        )}
        {!activeNote && (
          <div
            className={`notepad-empty flex-1 flex flex-col gap-3 items-center justify-center text-subtle select-none ${notepadStyles["notepad-empty"]}`}
          >
            <Icon name="note" />
            <p className="m-0">No note selected.</p>
            <button type="button" onClick={() => runNotepadAction(createNote())}>
              New Note
            </button>
          </div>
        )}
      </div>

      {activeNote && <NotepadFooter activeNote={activeNote} showPreview={showPreview} />}
      <NotepadImageModal
        image={pastedImage}
        onClose={() => {
          setPastedImage(null);
          requestAnimationFrame(focusNotepadEditor);
        }}
      />
    </div>
  );
}
