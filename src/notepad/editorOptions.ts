import { monaco } from "../editor/monaco";
import { editorFontOptions } from "../editor/font";
import { settingValue } from "../utils/settings";

export function notepadEditorOptions(
  settings: Record<string, unknown>,
  wordWrap: boolean,
  syntaxHighlight: boolean,
): monaco.editor.IStandaloneEditorConstructionOptions {
  const fontSize = settingValue(settings, "editor.fontSize");
  const lineHeight = settingValue(settings, "editor.lineHeight");
  const fontWeight = settingValue(settings, "editor.fontWeight");
  return {
    theme: "dark-modern",
    ...editorFontOptions(settings),
    fontSize: typeof fontSize === "number" ? fontSize : 14,
    lineHeight: typeof lineHeight === "number" ? lineHeight : 22,
    fontWeight:
      typeof fontWeight === "string" || typeof fontWeight === "number" ? String(fontWeight) : "400",
    wordWrap: wordWrap ? "on" : "off",
    copyWithSyntaxHighlighting: syntaxHighlight,
    bracketPairColorization: { enabled: syntaxHighlight },
    colorDecorators: syntaxHighlight,
    minimap: { enabled: false },
    lineNumbers: "on",
    lineNumbersMinChars: 3,
    folding: true,
    renderLineHighlight: "line",
    smoothScrolling: true,
    scrollBeyondLastLine: false,
    padding: { top: 10, bottom: 10 },
    automaticLayout: true,
    fixedOverflowWidgets: true,
    unicodeHighlight: { ambiguousCharacters: false },
    quickSuggestions: false,
    suggestOnTriggerCharacters: false,
    parameterHints: { enabled: false },
    hover: { enabled: "off" },
  };
}
