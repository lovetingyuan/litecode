import { beforeEach, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ write: vi.fn(), invoke: vi.fn() }));
vi.mock("@tauri-apps/plugin-log", () => ({ error: mocks.write }));
vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => true,
  invoke: mocks.invoke,
  Channel: class {},
  convertFileSrc: vi.fn(),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ label: "main" }) }));

beforeEach(() => {
  vi.resetModules();
  mocks.write.mockReset().mockResolvedValue(undefined);
  mocks.invoke.mockReset();
});

it("normalizes errors without serializing arbitrary payloads", async () => {
  const { normalizeLogError } = await import("./logging");
  expect(normalizeLogError({ code: "io", message: "Denied", text: "private" })).toEqual({
    code: "io",
    message: "Denied",
  });
  expect(normalizeLogError("failed")).toEqual({ message: "failed" });
  expect(normalizeLogError({ text: "private" }).message).toBe("Unknown error");
});

it("keeps stack traces out of user-facing errors while retaining the original for logging", async () => {
  const { errorMessage, stripErrorStack } = await import("./errorMessage");
  const { normalizeLogError } = await import("./logging");
  const message =
    "Error: Could not load the project.\r\n    at getProject (D:/src/tsserver.js:3:11)";
  expect(errorMessage({ code: -32603, message })).toBe("Could not load the project.");
  expect(stripErrorStack(message)).toBe("Error: Could not load the project.");
  expect(errorMessage({ code: -32603, message: "getProject@file:///src/tsserver.js:3:11" })).toBe(
    "The operation failed. (-32603)",
  );
  expect(normalizeLogError({ message }).message).toBe(message);
});

it("preserves full error details alongside simplified notification summaries", async () => {
  const { formatErrorNotice } = await import("./errorMessage");
  const { notify, notifyError, useApp } = await import("../store/store");

  const multiLine = {
    code: "git",
    message: "fatal: unable to access remote\nhint: check credentials",
  };
  expect(formatErrorNotice(multiLine)).toEqual({
    message: "fatal: unable to access remote",
    details: "Code: git\nfatal: unable to access remote\nhint: check credentials",
  });

  const longMessage = "x".repeat(240);
  expect(
    formatErrorNotice({ code: "formatter", message: longMessage }, { prefix: "Save failed" }),
  ).toEqual({
    message: "Save failed: The operation failed. (formatter)",
    details: `Save failed\n\nCode: formatter\n${longMessage}`,
  });

  const cause = new Error("root cause");
  const withCause = Object.assign(new Error("outer failure"), { cause });
  const formatted = formatErrorNotice(withCause);
  expect(formatted.message).toBe("outer failure");
  expect(formatted.details).toContain("outer failure");
  expect(formatted.details).toContain("Caused by:");
  expect(formatted.details).toContain("root cause");

  notifyError(multiLine);
  expect(useApp.getState().notice).toBe("fatal: unable to access remote");
  expect(useApp.getState().noticeDetails).toBe(
    "Code: git\nfatal: unable to access remote\nhint: check credentials",
  );

  notify("Copied branch name: main");
  expect(useApp.getState().notice).toBe("Copied branch name: main");
  expect(useApp.getState().noticeDetails).toBeNull();

  const rawWithStack = "Could not load file.\n    at load (file:///app.ts:1:2)";
  notify(rawWithStack);
  expect(useApp.getState().notice).toBe("Could not load file.");
  expect(useApp.getState().noticeDetails).toBe(rawWithStack);
});

it("ignores expected control flow, Monaco cancellations, and native-owned update errors", async () => {
  const { logError, logCommandError } = await import("./logging");
  const { call } = await import("./bridge");
  for (const code of [
    "cancelled",
    "workspaceTrust",
    "formatterTrust",
    "languageTrust",
    "lspStopped",
  ]) {
    logError("test", { code, message: "expected" });
  }
  const monacoCanceled = new Error("Canceled");
  monacoCanceled.name = "Canceled";
  logError("unhandled_rejection", monacoCanceled);
  const failure = new Error("Update failed");
  logCommandError("check_update", failure);
  logError("outer", failure);
  const missing = { code: "notFound", message: "Missing file" };
  mocks.invoke.mockRejectedValueOnce(missing);
  await expect(
    call("inspect_file", { path: "C:/project/missing.ts" }, { expectedCodes: ["notFound"] }),
  ).rejects.toBe(missing);
  expect(mocks.write).not.toHaveBeenCalled();

  const ioFailure = { code: "io", message: "Disk error" };
  mocks.invoke.mockRejectedValueOnce(ioFailure);
  await expect(
    call("inspect_file", { path: "C:/project/missing.ts" }, { expectedCodes: ["notFound"] }),
  ).rejects.toBe(ioFailure);
  expect(mocks.write).toHaveBeenCalledTimes(1);
});

it("deduplicates rethrown objects and bounds repeated errors", async () => {
  const { logError } = await import("./logging");
  const now = vi.spyOn(Date, "now").mockReturnValue(1000);
  const error = new Error("Disk failed");
  logError("save", error);
  logError("outer", error);
  logError("save", new Error("Disk failed"));
  expect(mocks.write).toHaveBeenCalledTimes(1);
  expect(JSON.parse(mocks.write.mock.calls[0][0])).toMatchObject({
    event: "save",
    window: "main",
    message: "Disk failed",
  });
  logError("save", new Error("Disk failed"), { path: "C:/project/other.ts" });
  expect(mocks.write).toHaveBeenCalledTimes(2);
  now.mockReturnValue(31_000);
  logError("save", new Error("Disk failed"));
  expect(mocks.write).toHaveBeenCalledTimes(3);
  expect(JSON.parse(mocks.write.mock.calls[2][0])).toMatchObject({ suppressed: 1 });
  now.mockRestore();
});

it("omits external tool and parser output", async () => {
  const { logError } = await import("./logging");
  logError("format", { code: "formatter", message: "private source", stack: "private stack" });
  expect(mocks.write.mock.calls[0][0]).not.toContain("private");
});

it("preserves the original command rejection when logging also fails", async () => {
  const failure = { code: "io", message: "Permission denied" };
  mocks.invoke.mockRejectedValue(failure);
  mocks.write.mockRejectedValue(new Error("Logger unavailable"));
  const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
  const { call } = await import("./bridge");
  await expect(
    call("save_document", { path: "C:/project/file.ts", text: "private buffer" }),
  ).rejects.toBe(failure);
  await Promise.resolve();
  expect(mocks.write.mock.calls[0][0]).not.toContain("private buffer");
  expect(JSON.parse(mocks.write.mock.calls[0][0]).path).toBe("C:/project/file.ts");
  expect(consoleError).toHaveBeenCalledTimes(1);
  consoleError.mockRestore();
});

it("does not fail on objects with throwing getters", async () => {
  const { logError } = await import("./logging");
  const error = Object.defineProperty({}, "message", {
    get: () => {
      throw new Error("getter");
    },
  });
  expect(() => logError("test", error)).not.toThrow();
});

it("installs global handlers once and records uncaught errors and rejected promises", async () => {
  const listeners = new Map<string, (event: unknown) => void>();
  const addEventListener = vi.fn((name: string, listener: (event: unknown) => void) => {
    listeners.set(name, listener);
  });
  vi.stubGlobal("window", { addEventListener });
  try {
    const { installErrorLogging } = await import("./logging");
    installErrorLogging();
    installErrorLogging();
    expect(addEventListener).toHaveBeenCalledTimes(2);
    listeners.get("error")?.({ error: new Error("Uncaught fixture") });
    listeners.get("unhandledrejection")?.({ reason: new Error("Rejected fixture") });
    expect(mocks.write.mock.calls.map(([record]) => JSON.parse(record).event)).toEqual([
      "uncaught_error",
      "unhandled_rejection",
    ]);
  } finally {
    vi.unstubAllGlobals();
  }
});
