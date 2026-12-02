import { callBinary, desktop } from "../core/bridge";
import type { PastedImage } from "../types/notepad";

export const MAX_PASTED_IMAGE_BYTES = 100 * 1024 * 1024;

type ImageFormatInfo = {
  extension: string;
  formatLabel: string;
};

const MIME_TO_FORMAT: Readonly<Record<string, ImageFormatInfo>> = {
  "image/png": { extension: "png", formatLabel: "PNG" },
  "image/jpeg": { extension: "jpg", formatLabel: "JPEG" },
  "image/jpg": { extension: "jpg", formatLabel: "JPEG" },
  "image/webp": { extension: "webp", formatLabel: "WEBP" },
  "image/gif": { extension: "gif", formatLabel: "GIF" },
  "image/bmp": { extension: "bmp", formatLabel: "BMP" },
  "image/x-ms-bmp": { extension: "bmp", formatLabel: "BMP" },
  "image/svg+xml": { extension: "svg", formatLabel: "SVG" },
  "image/avif": { extension: "avif", formatLabel: "AVIF" },
  "image/x-icon": { extension: "ico", formatLabel: "ICO" },
  "image/vnd.microsoft.icon": { extension: "ico", formatLabel: "ICO" },
  "image/tiff": { extension: "tiff", formatLabel: "TIFF" },
};

const EXTENSION_TO_MIME: Readonly<Record<string, string>> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  jpe: "image/jpeg",
  webp: "image/webp",
  gif: "image/gif",
  bmp: "image/bmp",
  svg: "image/svg+xml",
  avif: "image/avif",
  ico: "image/x-icon",
  tif: "image/tiff",
  tiff: "image/tiff",
};

const GENERIC_CLIPBOARD_NAMES = new Set([
  "",
  "blob",
  "image",
  "image.png",
  "image.jpg",
  "image.jpeg",
  "image.webp",
  "image.gif",
  "image.bmp",
  "image.svg",
  "image.avif",
  "image.ico",
  "image.tiff",
]);

function fileExtension(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? "";
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) {
    return "";
  }
  return base.slice(dot + 1).toLowerCase();
}

function normalizeMimeType(file: File): string | null {
  const rawMime = file.type.split(";")[0]?.trim().toLowerCase() ?? "";
  if (rawMime.startsWith("image/")) {
    return rawMime;
  }
  const ext = fileExtension(file.name);
  return EXTENSION_TO_MIME[ext] ?? null;
}

function resolveFormatInfo(mimeType: string, name: string): ImageFormatInfo {
  const known = MIME_TO_FORMAT[mimeType];
  if (known) {
    return known;
  }
  const extFromName = fileExtension(name);
  if (extFromName && /^[a-z0-9]{1,16}$/.test(extFromName)) {
    return { extension: extFromName, formatLabel: extFromName.toUpperCase() };
  }
  const subtype = mimeType.slice("image/".length).split("+")[0] ?? "";
  if (subtype && /^[a-z0-9]{1,16}$/.test(subtype)) {
    return { extension: subtype, formatLabel: subtype.toUpperCase() };
  }
  return { extension: "png", formatLabel: "IMAGE" };
}

function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

function timestampedImageName(extension: string, now: Date): string {
  const date = `${now.getFullYear()}${pad2(now.getMonth() + 1)}${pad2(now.getDate())}`;
  const time = `${pad2(now.getHours())}${pad2(now.getMinutes())}${pad2(now.getSeconds())}`;
  return `pasted-image-${date}-${time}.${extension}`;
}

function stripControlChars(value: string): string {
  let out = "";
  for (const ch of value) {
    const code = ch.charCodeAt(0);
    out += code < 0x20 || code === 0x7f ? "_" : ch;
  }
  return out;
}

function trimLeadingAndTrailingDots(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && value[start] === ".") {
    start++;
  }
  while (end > start && value[end - 1] === ".") {
    end--;
  }
  return value.slice(start, end);
}

function buildDefaultFileName(rawName: string, extension: string, now: Date): string {
  const base = (rawName.split(/[\\/]/).pop() ?? "").trim();
  if (GENERIC_CLIPBOARD_NAMES.has(base.toLowerCase())) {
    return timestampedImageName(extension, now);
  }
  const sanitized = trimLeadingAndTrailingDots(
    stripControlChars(base).replace(/[<>:"/\\|?*]/g, "_"),
  ).trim();
  if (!sanitized || GENERIC_CLIPBOARD_NAMES.has(sanitized.toLowerCase())) {
    return timestampedImageName(extension, now);
  }
  return fileExtension(sanitized) ? sanitized : `${sanitized}.${extension}`;
}

export function resolvePastedImageMeta(file: File, now = new Date()): PastedImage | null {
  if (file.size <= 0) {
    return null;
  }
  const mimeType = normalizeMimeType(file);
  if (!mimeType) {
    return null;
  }
  const { extension, formatLabel } = resolveFormatInfo(mimeType, file.name);
  return {
    file,
    mimeType,
    extension,
    formatLabel,
    defaultFileName: buildDefaultFileName(file.name, extension, now),
    size: file.size,
  };
}

type ClipboardFileItem = {
  readonly kind: string;
  getAsFile(): File | null;
};

type ClipboardImageSource = {
  getData(format: string): string;
  readonly items?: ArrayLike<ClipboardFileItem>;
  readonly files?: ArrayLike<File>;
};

function findImageInItems(items: ArrayLike<ClipboardFileItem>, now: Date): PastedImage | null {
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const file = item?.kind === "file" ? item.getAsFile() : null;
    const resolved = file ? resolvePastedImageMeta(file, now) : null;
    if (resolved) {
      return resolved;
    }
  }
  return null;
}

function findImageInFiles(files: ArrayLike<File>, now: Date): PastedImage | null {
  for (let i = 0; i < files.length; i++) {
    const file = files[i];
    const resolved = file ? resolvePastedImageMeta(file, now) : null;
    if (resolved) {
      return resolved;
    }
  }
  return null;
}

export function extractPastedImage(
  clipboardData: ClipboardImageSource | null | undefined,
  now = new Date(),
): PastedImage | null {
  if (!clipboardData || clipboardData.getData("text/plain").length > 0) {
    return null;
  }
  const fromItems = clipboardData.items ? findImageInItems(clipboardData.items, now) : null;
  if (fromItems) {
    return fromItems;
  }
  return clipboardData.files ? findImageInFiles(clipboardData.files, now) : null;
}

export async function savePastedImage(
  image: PastedImage,
  objectUrl?: string,
): Promise<string | null> {
  if (image.size <= 0) {
    throw new Error("Image data is empty.");
  }
  if (image.size > MAX_PASTED_IMAGE_BYTES) {
    throw new Error("Image exceeds the 100 MB size limit.");
  }
  if (desktop) {
    const buffer = await image.file.arrayBuffer();
    return callBinary<string | null>("notepad_save_image", buffer, {
      "x-file-name": encodeURIComponent(image.defaultFileName),
      "x-image-ext": image.extension,
    });
  }
  const url = objectUrl ?? URL.createObjectURL(image.file);
  const link = document.createElement("a");
  link.href = url;
  link.download = image.defaultFileName;
  document.body.appendChild(link);
  link.click();
  link.remove();
  if (!objectUrl) {
    URL.revokeObjectURL(url);
  }
  return image.defaultFileName;
}
