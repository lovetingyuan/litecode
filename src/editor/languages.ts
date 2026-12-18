import { Channel } from "@tauri-apps/api/core";
import {
  AbstractMessageReader,
  AbstractMessageWriter,
  type Message,
  type DataCallback,
  type Disposable,
} from "vscode-jsonrpc/browser";
import { MonacoLanguageClient } from "monaco-languageclient";
import * as vscode from "vscode";
import {
  MessageType,
  ShowMessageNotification,
  ShowMessageRequest,
} from "vscode-languageserver-protocol";
import {
  RegisteredFileSystemProvider,
  registerFileSystemOverlay,
  FileType,
  FileSystemProviderCapabilities,
} from "@codingame/monaco-vscode-files-service-override";
import { createModelReference } from "@codingame/monaco-vscode-api/monaco";
import { call, desktop, errorMessage } from "../core/bridge";
import { logError } from "../core/logging";
import { errorDetails, formatErrorNotice } from "../core/errorMessage";
import { useApp, setApp, notify, notifyError } from "../store/store";
import { monaco } from "./monaco";
import { models, openPath, normalize, visiblePath, checkpoint } from "./documents";
import type { DiskDocument } from "../types/types";
import { settingsSchema } from "../utils/settings";
import { cancelWorkspaceTrustPrompt, trustedCall } from "../core/workspaceTrust";

class IpcReader extends AbstractMessageReader {
  callback?: DataCallback;
  listen(callback: DataCallback): Disposable {
    this.callback = callback;
    return {
      dispose: () => {
        this.callback = undefined;
      },
    };
  }
  accept(message: Message) {
    if (
      "method" in message &&
      (message.method === ShowMessageNotification.method ||
        message.method === ShowMessageRequest.method) &&
      "params" in message &&
      typeof message.params === "object" &&
      message.params !== null &&
      "message" in message.params &&
      "type" in message.params &&
      (message.params.type === MessageType.Error || message.params.type === MessageType.Warning)
    ) {
      message.params.message = errorMessage(
        message.params.message,
        "The language service reported a problem.",
      );
    }
    this.callback?.(message);
  }
  close() {
    this.fireClose();
  }
}
function isDocumentTrustError(error: unknown) {
  return (
    typeof error === "object" && error !== null && "code" in error && error.code === "languageTrust"
  );
}

class IpcWriter extends AbstractMessageWriter {
  queue = Promise.resolve();
  constructor(private id: string) {
    super();
  }
  write(message: Message) {
    const send = this.queue.then(() => call<void>("lsp_send", { serverId: this.id, message }));
    // Keep the send queue resolved so a rejected document message never poisons subsequent LSP traffic.
    this.queue = send.catch(() => {});
    return send.catch((e) => {
      if (!isDocumentTrustError(e)) {
        this.fireError(e);
      }
      throw e;
    });
  }
  end() {
    this.fireClose();
  }
}

class LanguageClient extends MonacoLanguageClient {
  override error(message: string, data?: unknown) {
    // The client can force a notification with raw RPC data. LiteCode owns the user-facing copy.
    super.error(message, data, false);
  }
}

const clients = new Map<string, MonacoLanguageClient>();
const starting = new Map<string, Promise<void>>();
const failures = new Set<string>();
const failureDetails = new Map<string, string>();
const crashes = new Map<string, number[]>();
const references = new Map<string, { dispose(): void }>();
const startupTimeout = "Language server initialization timed out after 30 seconds.";
const crashWindowMs = 180_000;
const maxCrashRestarts = 3;
let languageEpoch = 0;
let stopping: Promise<void> | undefined;
let startsPaused = false;
let vueEnabled = false;
let enablingVue: Promise<void> | undefined;
const typescriptLanguages = ["typescript", "javascript", "typescriptreact", "javascriptreact"];
const supported = new Set([
  "typescript",
  "typescriptreact",
  "javascript",
  "javascriptreact",
  "html",
  "css",
  "scss",
  "less",
  "json",
  "jsonc",
  "rust",
]);
const serviceLanguages = new Set([...supported, "vue"]);
const formattingLanguages = new Set([...supported, "vue", "markdown"]);
export const canFormat = (language: string) => formattingLanguages.has(language);
function key(language: string) {
  return ["typescriptreact", "javascript", "javascriptreact"].includes(language)
    ? "typescript"
    : language;
}

class NativeFiles extends RegisteredFileSystemProvider {
  constructor() {
    super(false);
    this.capabilities = FileSystemProviderCapabilities.FileReadWrite;
  }
  override async readFile(uri: monaco.Uri) {
    const doc = Object.values(useApp.getState().docs).find(
      (d) => d.path && normalize(d.path) === normalize(uri.fsPath),
    );
    if (doc && models.has(doc.id)) {
      return new TextEncoder().encode(models.get(doc.id)!.getValue());
    }
    const disk = await call<DiskDocument>("language_document", { path: uri.fsPath });
    return new TextEncoder().encode(disk.text);
  }
  override async stat(uri: monaco.Uri) {
    const bytes = await this.readFile(uri);
    return { type: FileType.File, ctime: 0, mtime: Date.now(), size: bytes.byteLength };
  }
  override async writeFile(uri: monaco.Uri, bytes: Uint8Array) {
    const id = await openPath(uri.fsPath, { pinned: true, background: true });
    if (!id) {
      throw new Error("Could not open workspace edit target");
    }
    const m = models.get(id);
    if (!m) {
      throw new Error("Cannot apply text edits to a media or binary preview");
    }
    m.pushStackElement();
    m.pushEditOperations(
      [],
      [{ range: m.getFullModelRange(), text: new TextDecoder().decode(bytes) }],
      () => null,
    );
    m.pushStackElement();
    await checkpoint();
  }
}
let initialized = false;
export function initializeLanguages() {
  if (initialized) {
    return;
  }
  initialized = true;
  registerFileSystemOverlay(10, new NativeFiles());
  monaco.editor.registerEditorOpener({
    openCodeEditor: async (_source, resource, selection) => {
      if (resource.scheme !== "file") {
        return false;
      }
      try {
        await call("language_document", { path: resource.fsPath });
        const line =
          selection && "startLineNumber" in selection
            ? selection.startLineNumber
            : selection?.lineNumber;
        const column =
          selection && "startColumn" in selection ? selection.startColumn : selection?.column;
        await openPath(resource.fsPath, { pinned: true, line, column });
        return true;
      } catch (e) {
        notifyError(e);
        return false;
      }
    },
  });
  for (const language of formattingLanguages) {
    monaco.languages.registerDocumentFormattingEditProvider(language, {
      displayName: "LiteCode",
      async provideDocumentFormattingEdits(m, _options, token) {
        const version = m.getVersionId();
        try {
          const text = await formatModelText(m, language);
          if (token.isCancellationRequested || m.getVersionId() !== version) {
            notify("The document changed during formatting; stale edits were discarded.");
            return [];
          }
          return [{ range: m.getFullModelRange(), text, eol: formattedEndOfLine(text) }];
        } catch (e) {
          notifyError(e);
          return [];
        }
      },
    });
  }
}

export async function formatModelText(m: monaco.editor.ITextModel, language = m.getLanguageId()) {
  const doc = Object.values(useApp.getState().docs).find((d) => models.get(d.id) === m);
  return trustedCall<string>("format_document", {
    path: doc?.path ?? null,
    text: m.getValue(),
    language,
  });
}

// Monaco normalizes replacement text to the model's EOL unless it is changed explicitly.
function formattedEndOfLine(text: string) {
  const newline = /\r?\n/.exec(text)?.[0];
  if (newline === undefined) {
    return undefined;
  }
  return newline === "\r\n"
    ? monaco.editor.EndOfLineSequence.CRLF
    : monaco.editor.EndOfLineSequence.LF;
}

export async function formatModel(m: monaco.editor.ITextModel) {
  const version = m.getVersionId();
  const text = await formatModelText(m);
  if (m.isDisposed() || m.getVersionId() !== version) {
    throw new Error("The document changed during formatting; stale edits were discarded.");
  }
  if (m.getValue() !== text) {
    m.pushStackElement();
    m.pushEditOperations([], [{ range: m.getFullModelRange(), text }], () => null);
    const eol = formattedEndOfLine(text);
    if (eol !== undefined) {
      m.pushEOL(eol);
    }
    m.pushStackElement();
  }
}

async function registerLanguageModel(
  id: string,
  language: string,
  m: monaco.editor.ITextModel,
  epoch: number,
) {
  setApp({ languageStatus: `Registering ${language} document` });
  try {
    const reference = await createModelReference(m.uri);
    if (epoch !== languageEpoch || m.isDisposed()) {
      reference.dispose();
      return false;
    }
    references.set(id, reference);
  } catch (e) {
    notifyError(e, "Language document registration");
    return false;
  }
  return true;
}

function languageServerKind(serverId: string) {
  return serverId === "typescript" && vueEnabled ? "vue-typescript" : serverId;
}

export async function ensureLanguage(id: string, language: string) {
  if (!desktop || stopping || startsPaused || !serviceLanguages.has(language)) {
    return;
  }
  const m = models.get(id);
  if (!m || m.uri.scheme !== "file") {
    return;
  }
  const epoch = languageEpoch;
  const root = useApp.getState().root;
  try {
    await trustedCall("check_language_document", { path: m.uri.fsPath });
  } catch (e) {
    setApp({ languageStatus: errorMessage(e) });
    return;
  }
  if (epoch !== languageEpoch || m.isDisposed()) {
    return;
  }
  if (!references.has(id)) {
    if (!(await registerLanguageModel(id, language, m, epoch))) {
      return;
    }
  }
  const serverId = key(language);
  if (language === "vue" && !vueEnabled) {
    vueEnabled = true;
    enablingVue = (async () => {
      await starting.get("typescript");
      if (epoch !== languageEpoch) {
        return;
      }
      const previous = clients.get("typescript");
      if (previous) {
        clients.delete("typescript");
        await previous.stop(2000).catch(() => {});
        await call("lsp_stop", { serverId: "typescript" });
      }
      failures.delete("typescript");
      failureDetails.delete("typescript");
    })();
  }
  if (serverId === "typescript" || language === "vue") {
    await enablingVue;
  }
  if (epoch !== languageEpoch) {
    return;
  }
  if (language === "vue") {
    await startLanguage("typescript", "vue-typescript", root, epoch);
    if (epoch !== languageEpoch || !clients.has("typescript")) {
      return;
    }
  }
  return startLanguage(serverId, languageServerKind(serverId), root, epoch);
}

function languageSelector(serverId: string, language: string) {
  const languages =
    serverId === "typescript"
      ? [...typescriptLanguages, ...(language === "vue-typescript" ? ["vue"] : [])]
      : [language];
  return languages.map((lang) => ({ scheme: "file", language: lang }));
}

async function recoverCrashedLanguage(serverId: string, root: string | null, epoch: number) {
  if (stopping || startsPaused || epoch !== languageEpoch) {
    return;
  }
  const now = Date.now();
  const recent = (crashes.get(serverId) ?? []).filter((at) => now - at < crashWindowMs);
  recent.push(now);
  crashes.set(serverId, recent);
  if (recent.length > maxCrashRestarts) {
    setApp({ languageStatus: `${serverId} stopped` });
    notify(
      `The ${serverId} language service stopped unexpectedly. Use Language: Restart Language Services to start it again.`,
    );
    return;
  }
  setApp({ languageStatus: `Restarting ${serverId}` });
  if (serverId === "typescript" && vueEnabled) {
    const vue = clients.get("vue");
    if (vue) {
      clients.delete("vue");
      await vue.stop(2000).catch(() => {});
      await call("lsp_stop", { serverId: "vue" }).catch(() => {});
    }
    if (epoch !== languageEpoch || stopping || startsPaused) {
      return;
    }
    await startLanguage("typescript", "vue-typescript", root, epoch);
    if (epoch === languageEpoch && !stopping && !startsPaused && clients.has("typescript")) {
      await startLanguage("vue", "vue", root, epoch);
    }
    return;
  }
  if (serverId === "vue" && !clients.has("typescript")) {
    await startLanguage("typescript", "vue-typescript", root, epoch);
    if (epoch !== languageEpoch || stopping || startsPaused || !clients.has("typescript")) {
      return;
    }
  }
  await startLanguage(serverId, languageServerKind(serverId), root, epoch);
}

function reportLanguageStartFailure(serverId: string, error: unknown, clientCreated: boolean) {
  const timedOut = error instanceof Error && error.message === startupTimeout;
  logError("language_initialization_failed", error, { command: serverId, omitDetails: !timedOut });
  failures.add(serverId);
  const fallback = `Could not start the ${serverId} language service.`;
  const formatted = formatErrorNotice(error, { fallback });
  const message = clientCreated && !timedOut ? fallback : formatted.message;
  failureDetails.set(serverId, message);
  if (
    typeof error === "object" &&
    error !== null &&
    "code" in error &&
    error.code === "workspaceTrust"
  ) {
    setApp({ languageStatus: "Restricted Mode" });
  } else {
    const details = formatted.details ?? errorDetails(error);
    notify(message, details ? { details } : undefined);
  }
}

async function startLanguage(
  serverId: string,
  language: string,
  root: string | null,
  epoch: number,
) {
  if (clients.has(serverId) || failures.has(serverId)) {
    return;
  }
  if (starting.has(serverId)) {
    return starting.get(serverId);
  }
  const pending = (async () => {
    let client: MonacoLanguageClient | undefined;
    const reader = new IpcReader();
    const writer = new IpcWriter(serverId);
    const handleEvent = (event: { sequence: number; kind: string; message: Message | string }) => {
      if (event.kind === "message") {
        try {
          if (event.message && typeof event.message === "object") {
            reader.accept(event.message);
          }
        } catch (error) {
          logError("language_message_failed", error, { command: serverId });
        } finally {
          void call("lsp_ack", { serverId, sequence: event.sequence }).catch(() => {});
        }
      } else if (event.kind === "exit") {
        reader.close();
        if (epoch === languageEpoch && clients.get(serverId) === client) {
          clients.delete(serverId);
          void recoverCrashedLanguage(serverId, root, epoch);
        }
      } else if (event.kind === "error" && epoch === languageEpoch) {
        notify(`Could not communicate with the ${serverId} language service.`);
      }
    };
    try {
      const { description, initializationOptions } = await trustedCall<{
        description: string;
        initializationOptions: Record<string, unknown>;
      }>("lsp_start", () => ({
        serverId,
        language,
        onEvent: new Channel(handleEvent),
      }));
      if (epoch !== languageEpoch) {
        await call("lsp_stop", { serverId });
        return;
      }
      const selector = languageSelector(serverId, language);
      client = new LanguageClient({
        id: serverId,
        name: description,
        messageTransports: { reader, writer },
        clientOptions: {
          documentSelector: selector,
          workspaceFolder: root
            ? {
                uri: vscode.Uri.file(visiblePath(root)),
                name: root.split(/[\\/]/).pop() ?? root,
                index: 0,
              }
            : undefined,
          initializationOptions: { schemas: settingsSchemas(), ...initializationOptions },
          initializationFailedHandler: () => false,
          middleware: {
            workspace: {
              configuration: async (params) =>
                params.items.map((item) =>
                  item.section
                    ? (useApp.getState().settings[item.section] ?? {})
                    : useApp.getState().settings,
                ),
              handleApplyEdit: async (params) => applyWorkspaceEdit(params.edit, epoch),
            },
          },
          errorHandler: { error: () => ({ action: 1 }), closed: () => ({ action: 1 }) },
        },
      });
      if (language === "vue") {
        const vueClient = client;
        client.onNotification(
          "tsserver/request",
          async ([id, command, args]: [number, string, unknown]) => {
            let response: unknown = null;
            try {
              const result = await clients
                .get("typescript")
                ?.sendRequest<{ body?: unknown }>("workspace/executeCommand", {
                  command: "typescript.tsserverRequest",
                  arguments: [command, args],
                });
              response = result?.body ?? null;
            } catch {
              if (epoch === languageEpoch) {
                logError("vue_typescript_request_failed", {
                  code: "lspProtocol",
                  message: "Vue TypeScript request failed",
                });
                notify("Vue could not get TypeScript information.");
              }
            } finally {
              // Always respond, including errors, so Vue can release its pending request.
              if (epoch === languageEpoch) {
                await vueClient
                  .sendNotification("tsserver/response", [id, response])
                  .catch(() => {});
              }
            }
          },
        );
      }
      let timeout: ReturnType<typeof setTimeout> | undefined;
      try {
        await Promise.race([
          client.start(),
          new Promise<never>((_, reject) => {
            timeout = setTimeout(() => reject(new Error(startupTimeout)), 30_000);
          }),
        ]);
      } finally {
        clearTimeout(timeout);
      }
      if (!client.isRunning()) {
        throw new Error(`${description} did not start.`);
      }
      if (epoch === languageEpoch) {
        clients.set(serverId, client);
        setApp({ languageStatus: description });
      } else {
        await client.stop(2000).catch(() => {});
        await call("lsp_stop", { serverId });
      }
    } catch (e) {
      if (epoch === languageEpoch) {
        reportLanguageStartFailure(serverId, e, client !== undefined);
      }
      await call("lsp_stop", { serverId }).catch(() => {});
    } finally {
      starting.delete(serverId);
    }
  })();
  starting.set(serverId, pending);
  return pending;
}

export function languageReport() {
  return {
    services: [...clients].map(([id, c]) => ({
      id,
      running: c.isRunning(),
      capabilities: c.initializeResult?.capabilities,
    })),
    starting: [...starting.keys()],
    failures: Object.fromEntries(failureDetails),
    references: [...references.keys()],
    documents: vscode.workspace.textDocuments.map((d) => ({
      uri: d.uri.toString(),
      language: d.languageId,
      version: d.version,
    })),
  };
}

async function applyWorkspaceEdit(
  edit: import("vscode-languageserver-protocol").WorkspaceEdit,
  epoch: number,
) {
  try {
    if (epoch !== languageEpoch) {
      throw new Error("The workspace changed before these language-service edits were applied.");
    }
    const targets = new Map<
      string,
      { version?: number | null; edits: import("vscode-languageserver-protocol").TextEdit[] }
    >();
    for (const [uri, edits] of Object.entries(edit.changes ?? {})) {
      targets.set(uri, { edits });
    }
    function collectDocumentChanges() {
      for (const change of edit.documentChanges ?? []) {
        if (!("textDocument" in change)) {
          return {
            applied: false,
            failureReason:
              "This workspace edit contains file operations. Use Explorer for file operations.",
          };
        }
        const edits = change.edits.filter(
          (e): e is import("vscode-languageserver-protocol").TextEdit => "newText" in e,
        );
        if (edits.length !== change.edits.length) {
          return { applied: false, failureReason: "Snippet workspace edits are not supported" };
        }
        targets.set(change.textDocument.uri, { version: change.textDocument.version, edits });
      }
    }
    const failure = collectDocumentChanges();
    if (failure) {
      return failure;
    }
    const prepared: {
      m: monaco.editor.ITextModel;
      expected: number;
      edits: monaco.editor.IIdentifiedSingleEditOperation[];
    }[] = [];
    for (const [uri, target] of targets) {
      const path = monaco.Uri.parse(uri).fsPath;
      await call("language_document", { path });
      const id = await openPath(path, { pinned: true, background: true });
      if (!id) {
        throw new Error("Cannot open edit target");
      }
      const m = models.get(id);
      if (!m) {
        throw new Error("Cannot apply text edits to a media or binary preview");
      }
      if (target.version != null && target.version !== m.getVersionId()) {
        throw new Error(`${path} changed after the language server computed its edits`);
      }
      prepared.push({
        m,
        expected: m.getVersionId(),
        edits: target.edits.map((e) => ({
          range: new monaco.Range(
            e.range.start.line + 1,
            e.range.start.character + 1,
            e.range.end.line + 1,
            e.range.end.character + 1,
          ),
          text: e.newText,
        })),
      });
    }
    if (epoch !== languageEpoch || prepared.some((p) => p.expected !== p.m.getVersionId())) {
      throw new Error("A target changed while resolving workspace edits");
    }
    for (const { m, edits } of prepared) {
      m.pushStackElement();
      m.pushEditOperations([], edits, () => null);
      m.pushStackElement();
    }
    await checkpoint();
    return { applied: true };
  } catch (e) {
    logError("workspace_edit_failed", e);
    return { applied: false, failureReason: errorMessage(e) };
  }
}

export function releaseLanguageDocument(id: string) {
  references.get(id)?.dispose();
  references.delete(id);
}
export async function stopLanguages() {
  if (stopping) {
    return stopping;
  }
  languageEpoch++;
  cancelWorkspaceTrustPrompt();
  stopping = (async () => {
    const ids = new Set([...clients.keys(), ...starting.keys()]);
    await Promise.allSettled([...clients.values()].map((client) => client.stop(2000)));
    await Promise.allSettled([...ids].map((serverId) => call("lsp_stop", { serverId })));
    await Promise.allSettled(starting.values());
    await enablingVue;
    clients.clear();
    failures.clear();
    failureDetails.clear();
    crashes.clear();
    vueEnabled = false;
    enablingVue = undefined;
  })();
  try {
    await stopping;
  } finally {
    stopping = undefined;
  }
}

export async function restartLanguages() {
  await stopLanguages();
  await resumeLanguages();
}

async function resumeLanguages() {
  for (const doc of Object.values(useApp.getState().docs)) {
    if (!doc.large) {
      await ensureLanguage(doc.id, doc.language);
    }
  }
}

export async function retryWithoutTypeScriptWatchers(run: () => Promise<void>, error: unknown) {
  if (startsPaused || (!clients.has("typescript") && !starting.has("typescript"))) {
    throw error;
  }
  startsPaused = true;
  try {
    await stopLanguages();
    await run();
  } finally {
    startsPaused = false;
    void resumeLanguages().catch((error) => logError("language_resume_failed", error));
  }
}

export type SymbolItem = { name: string; path: string; line: number; column: number; kind: number };
function requestSymbols<T>(
  client: MonacoLanguageClient,
  workspace: boolean,
  query: string,
  activeModel: monaco.editor.ITextModel | undefined,
) {
  return client.sendRequest<T>(
    workspace ? "workspace/symbol" : "textDocument/documentSymbol",
    workspace ? { query } : { textDocument: { uri: activeModel!.uri.toString() } },
  );
}

export async function symbols(query: string, workspace: boolean): Promise<SymbolItem[]> {
  const output: SymbolItem[] = [];
  const s = useApp.getState();
  const doc = s.docs[s.groups.find((g) => g.id === s.activeGroup)?.active ?? ""];
  const activeModel = doc ? models.get(doc.id) : undefined;
  for (const client of clients.values()) {
    if (!client.isRunning()) {
      continue;
    }
    if (workspace && !client.initializeResult?.capabilities.workspaceSymbolProvider) {
      continue;
    }
    if (
      !workspace &&
      (!activeModel || !client.initializeResult?.capabilities.documentSymbolProvider)
    ) {
      continue;
    }
    type Symbol = {
      name: string;
      kind: number;
      location?: { uri: string; range: { start: { line: number; character: number } } };
      selectionRange?: { start: { line: number; character: number } };
      range?: { start: { line: number; character: number } };
      children?: Symbol[];
    };
    const response = await requestSymbols<Symbol[]>(client, workspace, query, activeModel);
    const visit = (list: Symbol[]) => {
      for (const symbol of list ?? []) {
        const start =
          symbol.location?.range?.start ?? symbol.selectionRange?.start ?? symbol.range?.start;
        if (start && symbol.name.toLowerCase().includes(query.toLowerCase())) {
          output.push({
            name: symbol.name,
            kind: symbol.kind,
            path: symbol.location
              ? monaco.Uri.parse(symbol.location.uri).fsPath
              : activeModel!.uri.fsPath,
            line: start.line + 1,
            column: start.character + 1,
          });
        }
        if (symbol.children) {
          visit(symbol.children);
        }
      }
    };
    visit(response);
    if (!workspace) {
      break;
    }
  }
  return output;
}

export function settingsSchemas() {
  return [
    {
      uri: "litecode://settings.schema.json",
      fileMatch: ["**/settings.json"],
      schema: settingsSchema,
    },
  ];
}
