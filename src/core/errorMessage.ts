import type { ErrorNotice, ErrorNoticeOptions } from "../types/notification";

const stackFrame = /^[ \t]*(?:at[ \t]+|traceback \(|stack backtrace:)/im;
const browserStackFrame = /^\w*@(?:file:|https?:)/m;
const maxCauseDepth = 3;

function readProperty(target: object, key: string): unknown {
  try {
    return Reflect.get(target, key);
  } catch {
    return undefined;
  }
}

function readCode(target: object): string {
  const code = readProperty(target, "code");
  if (Number.isInteger(code)) {
    return String(code);
  }
  return typeof code === "string" ? code.trim() : "";
}

function serializeUnknownObject(error: object): string {
  try {
    const json = JSON.stringify(error, null, 2);
    if (json && json !== "{}") {
      return json;
    }
  } catch {
    // Fall back to string conversion for circular or non-serializable objects.
  }
  try {
    const text = String(error).trim();
    return text && text !== "[object Object]" ? text : "";
  } catch {
    return "";
  }
}

function readStringProperty(target: object, key: string): string {
  const value = readProperty(target, key);
  return typeof value === "string" ? value.trim() : "";
}

function formatHeading(
  nameText: string,
  messageText: string,
  includeDefaultError: boolean,
): string {
  if (!nameText || (!includeDefaultError && nameText === "Error")) {
    return messageText;
  }
  return messageText.startsWith(`${nameText}:`) ? messageText : `${nameText}: ${messageText}`;
}

function appendPrimaryErrorParts(
  parts: string[],
  error: object,
  codeText: string,
  nameText: string,
  messageText: string,
  stackText: string,
) {
  if (stackText) {
    if (messageText && !stackText.includes(messageText)) {
      parts.push(formatHeading(nameText, messageText, true));
    }
    parts.push(stackText);
    return;
  }
  if (messageText) {
    parts.push(formatHeading(nameText, messageText, false));
    return;
  }
  if (!codeText) {
    const serialized = serializeUnknownObject(error);
    if (serialized) {
      parts.push(serialized);
    }
  }
}

function formatErrorDetails(
  error: unknown,
  seen = new WeakSet<object>(),
  depth = 0,
): string | null {
  if (typeof error === "string") {
    return error.trim() || null;
  }
  if (error === null || error === undefined) {
    return null;
  }
  if (typeof error !== "object") {
    return String(error).trim() || null;
  }
  if (seen.has(error) || depth > maxCauseDepth) {
    return null;
  }
  seen.add(error);

  const codeText = readCode(error);
  const nameText = readStringProperty(error, "name");
  const messageText = readStringProperty(error, "message");
  const stackText = readStringProperty(error, "stack");
  const cause = readProperty(error, "cause");

  const parts: string[] = [];
  if (codeText) {
    parts.push(`Code: ${codeText}`);
  }
  appendPrimaryErrorParts(parts, error, codeText, nameText, messageText, stackText);

  if (cause !== undefined) {
    const causeText = formatErrorDetails(cause, seen, depth + 1);
    if (causeText) {
      parts.push(`Caused by:\n${causeText}`);
    }
  }

  return parts.join("\n").trim() || null;
}

export function stripErrorStack(message: string): string {
  const frame = message.search(stackFrame);
  const browserFrame = message.search(browserStackFrame);
  const end = Math.min(
    frame === -1 ? message.length : frame,
    browserFrame === -1 ? message.length : browserFrame,
  );
  return message.slice(0, end).trim();
}

export function errorDetails(error: unknown): string | null {
  return formatErrorDetails(error);
}

export function errorMessage(error: unknown, fallback = "The operation failed."): string {
  const message =
    typeof error === "object" && error !== null ? readProperty(error, "message") : error;
  const code = typeof error === "object" && error !== null ? readProperty(error, "code") : null;

  const firstLine =
    typeof message === "string"
      ? stripErrorStack(
          message
            .trimStart()
            .split(/[\r\n\u2028\u2029]/, 1)[0]
            ?.replace(/^(?:\w*Error|Exception)(?: \[[\w-]+\])?:\s*/i, "") ?? "",
        )
      : "";
  if (firstLine && firstLine.length <= 200) {
    return firstLine;
  }
  return Number.isInteger(code) || (typeof code === "string" && /^[\w-]{1,32}$/.test(code))
    ? `${fallback} (${code})`
    : fallback;
}

export function formatErrorNotice(error: unknown, options: ErrorNoticeOptions = {}): ErrorNotice {
  const fallback = options.fallback ?? "The operation failed.";
  const summary = errorMessage(error, fallback);
  const message = options.prefix ? `${options.prefix}: ${summary}` : summary;
  const raw = errorDetails(error);
  let details: string | null = null;
  if (raw && raw !== summary) {
    details = options.prefix ? `${options.prefix}\n\n${raw}` : raw;
  }
  return { message, details };
}
