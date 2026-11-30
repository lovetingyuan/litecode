import { execFileSync } from "node:child_process";
import { copyFile, mkdir } from "node:fs/promises";
import path from "node:path";

if (process.platform !== "win32") {
  process.exit(0);
}

execFileSync(
  "cargo",
  [
    "build",
    "--release",
    "--locked",
    "--manifest-path",
    "src-tauri/Cargo.toml",
    "-p",
    "litecode-cli",
    "--bin",
    "litecode-cli",
  ],
  { stdio: "inherit" },
);

const binDir = path.join("src-tauri", "bin");
await mkdir(binDir, { recursive: true });
await copyFile(
  path.join("src-tauri", "target", "release", "litecode-cli.exe"),
  path.join(binDir, "litecode.exe"),
);
