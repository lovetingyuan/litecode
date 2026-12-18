import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { editor } from "monaco-editor";
import { notify } from "../store/store";

type ClientOptions = {
  messageTransports: {
    reader: { listen: (callback: (message: unknown) => void) => unknown };
    writer: { write: (message: unknown) => Promise<void> };
  };
  clientOptions: {
    documentSelector: { scheme: string; language: string }[];
    initializationOptions: Record<string, unknown>;
    workspaceFolder?: { uri: string };
    middleware: {
      workspace: { handleApplyEdit: (params: { edit: object }) => Promise<{ applied: boolean }> };
    };
  };
};

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
  ask: vi.fn(),
  writerError: vi.fn(),
  messages: [] as unknown[],
  callbacks: new Map<number, (message: unknown) => void>(),
  reference: vi.fn(),
  clients: [] as {
    options: ClientOptions;
    running: boolean;
    start: () => Promise<void>;
    stop: () => Promise<void>;
    handlers: Map<string, (params: unknown) => Promise<void>>;
    sendRequest: ReturnType<typeof vi.fn>;
    sendNotification: ReturnType<typeof vi.fn>;
  }[],
  state: { root: "C:/a", settings: {}, docs: {} },
  models: new Map(),
}));
vi.mock("vscode-jsonrpc/browser", () => ({
  AbstractMessageReader: class {
    fireClose() {}
  },
  AbstractMessageWriter: class {
    fireError(error: unknown) {
      mocks.writerError(error);
    }
    fireClose() {}
  },
}));
vi.mock("vscode", () => ({
  Uri: { file: (path: string) => path },
  workspace: { textDocuments: [] },
}));
vi.mock("monaco-languageclient", () => ({
  MonacoLanguageClient: class {
    running = false;
    handlers = new Map();
    sendRequest = vi.fn().mockResolvedValue({ body: { result: true } });
    sendNotification = vi.fn().mockResolvedValue(undefined);
    onNotification(method: string, handler: (params: unknown) => Promise<void>) {
      this.handlers.set(method, handler);
    }
    constructor(public options: (typeof mocks.clients)[number]["options"]) {
      mocks.clients.push(this);
    }
    async start() {
      this.options.messageTransports.reader.listen((message) => mocks.messages.push(message));
      this.running = true;
    }
    async stop() {
      this.running = false;
    }
    isRunning() {
      return this.running;
    }
  },
}));
vi.mock("@codingame/monaco-vscode-files-service-override", () => ({
  RegisteredFileSystemProvider: class {},
}));
vi.mock("@codingame/monaco-vscode-api/monaco", () => ({ createModelReference: mocks.reference }));
vi.mock("../core/bridge", async () => ({
  ...(await import("../core/errorMessage")),
  call: mocks.call,
  desktop: true,
}));
vi.mock("../components/dialog", () => ({ ask: mocks.ask }));
vi.mock("../store/store", () => ({
  useApp: { getState: () => mocks.state },
  setApp: vi.fn(),
  notify: vi.fn(),
  notifyError: vi.fn(),
}));
vi.mock("./monaco", () => ({ monaco: {} }));
vi.mock("./documents", () => ({ models: mocks.models, visiblePath: (path: string) => path }));

beforeEach(() => {
  vi.resetModules();
  vi.clearAllMocks();
  vi.useFakeTimers();
  mocks.callbacks.clear();
  mocks.messages.length = 0;
  let callbackId = 0;
  vi.stubGlobal("window", {
    __TAURI_INTERNALS__: {
      transformCallback: (callback: (message: unknown) => void) => {
        mocks.callbacks.set(++callbackId, callback);
        return callbackId;
      },
      unregisterCallback: (id: number) => mocks.callbacks.delete(id),
    },
  });
  mocks.state.root = "C:/a";
  mocks.clients.length = 0;
  mocks.models.clear();
  mocks.models.set("doc", { uri: { scheme: "file" }, isDisposed: () => false });
  mocks.reference.mockResolvedValue({ dispose: vi.fn() });
  mocks.call.mockResolvedValue({ description: "service", initializationOptions: {} });
});
afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("does not register or upgrade a Vue document when native document trust is denied", async () => {
  mocks.call.mockRejectedValue({ code: "languageTrust", message: "Open and trust this folder" });
  const { ensureLanguage } = await import("./languages");
  await ensureLanguage("doc", "vue");
  expect(mocks.reference).not.toHaveBeenCalled();
  expect(mocks.clients).toHaveLength(0);
  expect(mocks.call.mock.calls.map(([name]) => name)).toEqual(["check_language_document"]);
});

it("supports Markdown formatting without starting a language server", async () => {
  const { canFormat, ensureLanguage } = await import("./languages");
  expect(canFormat("markdown")).toBe(true);
  await ensureLanguage("doc", "markdown");
  expect(mocks.call).not.toHaveBeenCalled();
  expect(mocks.clients).toHaveLength(0);
});

it("formats an untitled Markdown document through the native formatter", async () => {
  const { formatModelText } = await import("./languages");
  const input = "# Title\n\n\n\nParagraph.\n";
  const output = "# Title\n\nParagraph.\n";
  mocks.call.mockResolvedValueOnce(output);
  const text = await formatModelText({
    getLanguageId: () => "markdown",
    getValue: () => input,
  } as unknown as editor.ITextModel);
  expect(text).toBe(output);
  expect(mocks.call).toHaveBeenCalledWith("format_document", {
    path: null,
    text: input,
    language: "markdown",
  });
});

it("routes JSONC through the native formatter and propagates configuration failures", async () => {
  const { formatModelText } = await import("./languages");
  const input = '{// comment\n"value":1,}';
  // Only the methods read by formatModelText are needed in this formatter boundary test.
  const model = {
    getLanguageId: () => "jsonc",
    getValue: () => input,
  } as unknown as editor.ITextModel;
  const error = { code: "formatter", message: "Invalid Prettier configuration" };
  mocks.call.mockRejectedValueOnce(error);
  await expect(formatModelText(model)).rejects.toBe(error);
  expect(mocks.call).toHaveBeenCalledWith("format_document", {
    path: null,
    text: input,
    language: "jsonc",
  });
});

it("reinitializes services with the new workspace after stopping the old clients", async () => {
  const { ensureLanguage, stopLanguages, languageReport } = await import("./languages");
  await ensureLanguage("doc", "typescript");
  expect(mocks.clients[0].options.clientOptions.workspaceFolder?.uri).toBe("C:/a");
  await stopLanguages();
  expect(mocks.clients[0].running).toBe(false);
  expect(
    await mocks.clients[0].options.clientOptions.middleware.workspace.handleApplyEdit({ edit: {} }),
  ).toMatchObject({ applied: false });
  mocks.state.root = "C:/b";
  await ensureLanguage("doc", "typescript");
  expect(mocks.clients[1].options.clientOptions.workspaceFolder?.uri).toBe("C:/b");
  expect(languageReport().services).toHaveLength(1);
});

it("drains an in-flight start and prevents its stale client from being registered", async () => {
  const { ensureLanguage, stopLanguages, languageReport } = await import("./languages");
  let complete!: (description: { description: string; initializationOptions: object }) => void;
  mocks.call.mockImplementation((command) =>
    command === "lsp_start"
      ? new Promise<{ description: string; initializationOptions: object }>((resolve) => {
          complete = resolve;
        })
      : Promise.resolve(undefined),
  );
  const starting = ensureLanguage("doc", "typescript");
  await vi.waitFor(() => expect(complete).toBeDefined());
  const stopped = stopLanguages();
  complete({ description: "old service", initializationOptions: {} });
  await Promise.all([starting, stopped]);
  expect(mocks.clients).toHaveLength(0);
  expect(languageReport().services).toHaveLength(0);
  expect(languageReport().starting).toHaveLength(0);
});

it("upgrades TypeScript once for concurrent Vue documents and restores normal selection after a workspace change", async () => {
  const { ensureLanguage, stopLanguages, languageReport, canFormat } = await import("./languages");
  await ensureLanguage("doc", "typescript");
  const previous = mocks.clients[0];
  const oldChannel = mocks.call.mock.calls.find(([command]) => command === "lsp_start")![1].onEvent;
  await Promise.all([ensureLanguage("doc", "vue"), ensureLanguage("doc", "vue")]);
  expect(previous.running).toBe(false);
  expect(mocks.clients).toHaveLength(3);
  expect(mocks.clients[1].options.clientOptions.documentSelector).toEqual([
    { scheme: "file", language: "typescript" },
    { scheme: "file", language: "javascript" },
    { scheme: "file", language: "typescriptreact" },
    { scheme: "file", language: "javascriptreact" },
    { scheme: "file", language: "vue" },
  ]);
  expect(mocks.clients[2].options.clientOptions.documentSelector).toEqual([
    { scheme: "file", language: "vue" },
  ]);
  expect(
    mocks.call.mock.calls
      .filter(([command]) => command === "lsp_start")
      .map(([, args]) => args.language),
  ).toEqual(["typescript", "vue-typescript", "vue"]);
  oldChannel.onmessage({ kind: "exit" });
  expect(languageReport().services).toHaveLength(2);
  expect(canFormat("vue")).toBe(true);
  await stopLanguages();
  await ensureLanguage("doc", "typescript");
  expect(mocks.clients[3].options.clientOptions.documentSelector).not.toContainEqual({
    scheme: "file",
    language: "vue",
  });
});

it("passes native initialization options and forwards Vue requests to TypeScript, answering errors too", async () => {
  mocks.call.mockResolvedValue({
    description: "service",
    initializationOptions: { plugins: [{ name: "@vue/typescript-plugin" }] },
  });
  const { ensureLanguage } = await import("./languages");
  await ensureLanguage("doc", "vue");
  const [typescript, vue] = mocks.clients;
  expect(typescript.options.clientOptions.initializationOptions.plugins).toEqual([
    { name: "@vue/typescript-plugin" },
  ]);
  const forward = vue.handlers.get("tsserver/request")!;
  await forward([1, "_vue:projectInfo", { file: "C:/a/App.vue" }]);
  expect(typescript.sendRequest).toHaveBeenCalledWith("workspace/executeCommand", {
    command: "typescript.tsserverRequest",
    arguments: ["_vue:projectInfo", { file: "C:/a/App.vue" }],
  });
  expect(vue.sendNotification).toHaveBeenLastCalledWith("tsserver/response", [1, { result: true }]);
  typescript.sendRequest.mockRejectedValueOnce(
    new Error("Request failed: Debug Failure.\n    at getProject (D:/project/tsserver.js:3:11)"),
  );
  await forward([2, "_vue:projectInfo", {}]);
  expect(notify).toHaveBeenLastCalledWith("Vue could not get TypeScript information.");
  expect(vue.sendNotification).toHaveBeenLastCalledWith("tsserver/response", [2, null]);
});

it("drains a pending TypeScript startup before enabling the Vue plugin", async () => {
  const { ensureLanguage } = await import("./languages");
  let complete!: (info: object) => void;
  mocks.call.mockImplementation((command, args) =>
    command === "lsp_start" && args.language === "typescript"
      ? new Promise((resolve) => {
          complete = resolve;
        })
      : Promise.resolve({ description: "service", initializationOptions: {} }),
  );
  const starting = ensureLanguage("doc", "typescript");
  await vi.waitFor(() => expect(complete).toBeDefined());
  const vue = ensureLanguage("doc", "vue");
  complete({ description: "old service", initializationOptions: {} });
  await Promise.all([starting, vue]);
  expect(mocks.clients).toHaveLength(3);
  expect(mocks.clients[0].running).toBe(false);
  expect(mocks.clients[1].running).toBe(true);
});

it("does not start Vue without its TypeScript companion", async () => {
  mocks.call.mockImplementation((command) =>
    command === "lsp_start" ? Promise.reject(new Error("missing Vue plugin")) : Promise.resolve(),
  );
  const { ensureLanguage, languageReport } = await import("./languages");
  await ensureLanguage("doc", "vue");
  expect(mocks.call.mock.calls.filter(([command]) => command === "lsp_start")).toHaveLength(1);
  expect(languageReport().failures.typescript).toContain("missing Vue plugin");
});

it("recreates the real Channel after a trust rejection and delivers messages with acknowledgements", async () => {
  mocks.ask.mockResolvedValue("Trust Workspace");
  const channels: { id: number }[] = [];
  mocks.call.mockImplementation(async (command, args) => {
    if (command !== "lsp_start") {
      return;
    }
    channels.push(args.onEvent);
    if (channels.length === 1) {
      mocks.callbacks.get(args.onEvent.id)!({ index: 0, end: true });
      throw { code: "workspaceTrust", message: "Restricted Mode" };
    }
    return { description: "trusted service", initializationOptions: {} };
  });
  const { ensureLanguage, languageReport } = await import("./languages");
  await ensureLanguage("doc", "typescript");
  expect(channels).toHaveLength(2);
  expect(channels[0].id).not.toBe(channels[1].id);
  expect(mocks.callbacks.has(channels[0].id)).toBe(false);
  const deliver = mocks.callbacks.get(channels[1].id)!;
  const messages = [
    { jsonrpc: "2.0", id: 1, result: { capabilities: {} } },
    {
      jsonrpc: "2.0",
      method: "textDocument/publishDiagnostics",
      params: { uri: "file:///C:/a/main.ts", diagnostics: [] },
    },
    {
      jsonrpc: "2.0",
      id: 2,
      method: "window/showMessageRequest",
      params: {
        type: 1,
        message:
          "Error: Could not load the project.\n    at getProject (D:/project/tsserver.js:3:11)",
        actions: [{ title: "Retry" }],
      },
    },
  ];
  messages.forEach((message, index) =>
    deliver({ index, message: { kind: "message", sequence: index + 1, message } }),
  );
  expect(mocks.messages).toEqual([
    messages[0],
    messages[1],
    {
      jsonrpc: "2.0",
      id: 2,
      method: "window/showMessageRequest",
      params: { type: 1, message: "Could not load the project.", actions: [{ title: "Retry" }] },
    },
  ]);
  expect(mocks.call).toHaveBeenCalledWith("lsp_ack", { serverId: "typescript", sequence: 3 });
  expect(languageReport().services).toEqual([
    { id: "typescript", running: true, capabilities: undefined },
  ]);
});

it("does not retry LSP startup when trust is denied", async () => {
  mocks.ask.mockResolvedValue("Restricted Mode");
  mocks.call.mockRejectedValue({ code: "workspaceTrust" });
  const { ensureLanguage, languageReport } = await import("./languages");
  await ensureLanguage("doc", "typescript");
  expect(mocks.call.mock.calls.filter(([command]) => command === "lsp_start")).toHaveLength(0);
  expect(mocks.reference).not.toHaveBeenCalled();
  expect(mocks.clients).toHaveLength(0);
  expect(languageReport().services).toHaveLength(0);
  expect(mocks.call.mock.calls.some(([command]) => command === "set_workspace_trust")).toBe(false);
});

it("does not retry or register an old client when the workspace changes during the trust prompt", async () => {
  let approve!: (choice: string) => void;
  mocks.ask.mockReturnValue(
    new Promise<string>((resolve) => {
      approve = resolve;
    }),
  );
  mocks.call.mockRejectedValue({ code: "workspaceTrust" });
  const { ensureLanguage, stopLanguages, languageReport } = await import("./languages");
  const pending = ensureLanguage("doc", "typescript");
  await vi.waitFor(() => expect(mocks.ask).toHaveBeenCalledOnce());
  const stopped = stopLanguages();
  mocks.state.root = "C:/b";
  approve("Trust Workspace");
  await Promise.all([pending, stopped]);
  expect(mocks.clients).toHaveLength(0);
  expect(languageReport().services).toHaveLength(0);
  expect(mocks.call.mock.calls.filter(([command]) => command === "lsp_start")).toHaveLength(0);
  expect(mocks.reference).not.toHaveBeenCalled();
});

it("keeps delivering LSP messages after a rejected send without poisoning the writer queue", async () => {
  const trustError = { code: "languageTrust", message: "Outside workspace" };
  let sendCount = 0;
  mocks.call.mockImplementation(async (command) => {
    if (command === "lsp_start") {
      return { description: "service", initializationOptions: {} };
    }
    if (command === "lsp_send") {
      sendCount++;
      if (sendCount === 1) {
        throw trustError;
      }
    }
  });
  const { ensureLanguage } = await import("./languages");
  await ensureLanguage("doc", "typescript");
  const writer = mocks.clients[0].options.messageTransports.writer;
  await expect(writer.write({ jsonrpc: "2.0", method: "textDocument/didOpen" })).rejects.toBe(
    trustError,
  );
  expect(mocks.writerError).not.toHaveBeenCalled();
  await expect(
    writer.write({ jsonrpc: "2.0", id: 1, method: "textDocument/definition" }),
  ).resolves.toBeUndefined();
  expect(mocks.call.mock.calls.filter(([command]) => command === "lsp_send")).toHaveLength(2);
});

it("acknowledges LSP messages even if a listener throws and auto-restarts crashed services up to the limit", async () => {
  const channels: { id: number }[] = [];
  mocks.call.mockImplementation(async (command, args) => {
    if (command === "lsp_start") {
      channels.push(args.onEvent);
      return { description: "service", initializationOptions: {} };
    }
  });
  const { ensureLanguage, languageReport } = await import("./languages");
  await ensureLanguage("doc", "typescript");
  const reader = mocks.clients[0].options.messageTransports.reader;
  reader.listen(() => {
    throw new Error("boom");
  });
  mocks.callbacks.get(channels[0].id)!({
    index: 0,
    message: { kind: "message", sequence: 7, message: { jsonrpc: "2.0", method: "test" } },
  });
  expect(mocks.call).toHaveBeenCalledWith("lsp_ack", { serverId: "typescript", sequence: 7 });

  // Unexpected exits restart up to 3 times within the crash window, then stop retrying.
  for (let i = 0; i < 3; i++) {
    mocks.callbacks.get(channels[i].id)!({
      index: i === 0 ? 1 : 0,
      message: { kind: "exit", sequence: 0 },
    });
    await vi.waitFor(() => {
      expect(channels).toHaveLength(i + 2);
      expect(languageReport().services).toHaveLength(1);
    });
  }
  mocks.callbacks.get(channels[3].id)!({ index: 0, message: { kind: "exit", sequence: 0 } });
  await Promise.resolve();
  expect(channels).toHaveLength(4);
  expect(languageReport().services).toHaveLength(0);
  expect(notify).toHaveBeenLastCalledWith(
    "The typescript language service stopped unexpectedly. Use Language: Restart Language Services to start it again.",
  );
});

it("formats Vue documents through the native formatter", async () => {
  const { canFormat, formatModelText } = await import("./languages");
  expect(canFormat("vue")).toBe(true);
  const input = "<template><div  >hi</div></template>";
  const output = "<template>\n  <div>hi</div>\n</template>\n";
  mocks.call.mockResolvedValueOnce(output);
  // Only the methods read by formatModelText are needed in this formatter boundary test.
  const text = await formatModelText({
    getLanguageId: () => "vue",
    getValue: () => input,
  } as unknown as editor.ITextModel);
  expect(text).toBe(output);
  expect(mocks.call).toHaveBeenCalledWith("format_document", {
    path: null,
    text: input,
    language: "vue",
  });
});
