#!/usr/bin/env node

import { spawn, spawnSync } from "node:child_process";
import { createHash, timingSafeEqual } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const pkg = JSON.parse(
  fs.readFileSync(path.join(__dirname, "..", "package.json"), "utf8"),
);

export const CLI_VERSION = pkg.version;
const DEFAULT_RELEASE_BASE = `https://github.com/boxfab/cli/releases/download/v${CLI_VERSION}`;

export function resolvePlatformTarget(
  platform = process.platform,
  arch = process.arch,
) {
  if (platform === "linux" && arch === "x64") {
    return {
      label: "linux-x86_64",
      archive: "boxfab-linux-x86_64.tar.gz",
      binaryName: "boxfab",
      format: "tar.gz",
    };
  }
  if (platform === "darwin" && arch === "arm64") {
    return {
      label: "darwin-arm64",
      archive: "boxfab-darwin-arm64.tar.gz",
      binaryName: "boxfab",
      format: "tar.gz",
    };
  }
  if (platform === "darwin" && arch === "x64") {
    return {
      label: "darwin-x86_64",
      archive: "boxfab-darwin-x86_64.tar.gz",
      binaryName: "boxfab",
      format: "tar.gz",
    };
  }
  if (platform === "win32" && arch === "x64") {
    return {
      label: "windows-x86_64",
      archive: "boxfab-windows-x86_64.zip",
      binaryName: "boxfab.exe",
      format: "zip",
    };
  }
  throw new Error(
    `Unsupported platform/architecture for @boxfab/cli: ${platform}/${arch}. ` +
      "Supported targets: linux/x64, darwin/arm64, darwin/x64, win32/x64.",
  );
}

export function resolveCacheDir(env = process.env, platform = process.platform) {
  if (env.BOXFAB_CLI_CACHE_DIR && env.BOXFAB_CLI_CACHE_DIR.trim()) {
    return env.BOXFAB_CLI_CACHE_DIR.trim();
  }
  if (platform === "win32") {
    const localAppData =
      env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local");
    return path.join(localAppData, "boxfab", "cli");
  }
  const xdgCache = env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache");
  return path.join(xdgCache, "boxfab", "cli");
}

export function parseSha256Sums(content) {
  const map = new Map();
  for (const rawLine of content.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line);
    if (match) {
      map.set(match[2].trim(), match[1].toLowerCase());
    }
  }
  return map;
}

export function verifySha256(bytes, expectedHex, filename) {
  const actualHex = createHash("sha256").update(bytes).digest("hex");
  const expectedBuf = Buffer.from(expectedHex.toLowerCase(), "hex");
  const actualBuf = Buffer.from(actualHex, "hex");
  if (
    expectedBuf.length !== 32 ||
    actualBuf.length !== 32 ||
    !timingSafeEqual(expectedBuf, actualBuf)
  ) {
    throw new Error(
      `SHA-256 verification failed for ${filename}: expected ${expectedHex}, got ${actualHex}`,
    );
  }
  return actualHex;
}

async function fetchBuffer(url) {
  const response = await fetch(url, {
    redirect: "follow",
    headers: { "User-Agent": `boxfab-cli-npm/${CLI_VERSION}` },
  });
  if (!response.ok) {
    throw new Error(
      `Failed to download ${url}: HTTP ${response.status} ${response.statusText}`,
    );
  }
  return Buffer.from(await response.arrayBuffer());
}

function extractArchive(archivePath, destDir, format) {
  if (format === "tar.gz") {
    const res = spawnSync("tar", ["-xzf", archivePath, "-C", destDir], {
      stdio: "pipe",
      encoding: "utf8",
    });
    if (res.status !== 0) {
      throw new Error(
        `Failed to extract ${archivePath}: ${res.stderr || res.error?.message || "tar failed"}`,
      );
    }
    return;
  }

  if (format === "zip") {
    const escapedArchive = archivePath.replace(/'/g, "''");
    const escapedDest = destDir.replace(/'/g, "''");
    const res = spawnSync(
      "powershell",
      [
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        `Expand-Archive -LiteralPath '${escapedArchive}' -DestinationPath '${escapedDest}' -Force`,
      ],
      { stdio: "pipe", encoding: "utf8" },
    );
    if (res.status !== 0) {
      throw new Error(
        `Failed to extract ${archivePath}: ${res.stderr || res.error?.message || "Expand-Archive failed"}`,
      );
    }
    return;
  }

  throw new Error(`Unsupported archive format: ${format}`);
}

export async function ensureBinary({
  version = CLI_VERSION,
  releaseBaseUrl = process.env.BOXFAB_CLI_RELEASE_BASE_URL || DEFAULT_RELEASE_BASE,
  cacheDir = resolveCacheDir(),
  platform = process.platform,
  arch = process.arch,
  binaryOverride = process.env.BOXFAB_CLI_BINARY,
} = {}) {
  if (binaryOverride && binaryOverride.trim()) {
    return binaryOverride.trim();
  }

  const target = resolvePlatformTarget(platform, arch);
  const targetDir = path.join(cacheDir, `v${version}`, target.label);
  const binaryPath = path.join(targetDir, target.binaryName);

  if (fs.existsSync(binaryPath)) {
    return binaryPath;
  }

  fs.mkdirSync(targetDir, { recursive: true });
  const stageDir = fs.mkdtempSync(path.join(targetDir, ".stage-"));

  try {
    const base = releaseBaseUrl.replace(/\/+$/, "");
    const sumsUrl = `${base}/SHA256SUMS.txt`;
    const archiveUrl = `${base}/${target.archive}`;

    const sumsText = (await fetchBuffer(sumsUrl)).toString("utf8");
    const sums = parseSha256Sums(sumsText);
    const expectedHash = sums.get(target.archive);
    if (!expectedHash) {
      throw new Error(
        `Release SHA256SUMS.txt did not contain an entry for ${target.archive}`,
      );
    }

    const archiveBytes = await fetchBuffer(archiveUrl);
    verifySha256(archiveBytes, expectedHash, target.archive);

    const archivePath = path.join(stageDir, target.archive);
    fs.writeFileSync(archivePath, archiveBytes);

    const extractDir = path.join(stageDir, "extract");
    fs.mkdirSync(extractDir, { recursive: true });
    extractArchive(archivePath, extractDir, target.format);

    const extractedBinary = path.join(extractDir, target.binaryName);
    if (!fs.existsSync(extractedBinary)) {
      throw new Error(
        `Archive ${target.archive} did not contain expected binary ${target.binaryName}`,
      );
    }

    if (platform !== "win32") {
      fs.chmodSync(extractedBinary, 0o755);
    }

    try {
      fs.renameSync(extractedBinary, binaryPath);
    } catch (err) {
      if (!fs.existsSync(binaryPath)) {
        fs.copyFileSync(extractedBinary, binaryPath);
        if (platform !== "win32") {
          fs.chmodSync(binaryPath, 0o755);
        }
      } else if (err && err.code !== "EEXIST") {
        throw err;
      }
    }

    return binaryPath;
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }
}

async function main() {
  try {
    const binaryPath = await ensureBinary();
    const child = spawn(binaryPath, process.argv.slice(2), {
      stdio: "inherit",
    });

    child.on("error", (err) => {
      process.stderr.write(`Failed to launch boxfab binary: ${err.message}\n`);
      process.exit(1);
    });

    child.on("exit", (code, signal) => {
      if (signal) {
        process.kill(process.pid, signal);
      } else {
        process.exit(code ?? 1);
      }
    });
  } catch (err) {
    process.stderr.write(`Error: ${err instanceof Error ? err.message : String(err)}\n`);
    process.exit(1);
  }
}

const isEntrypoint =
  process.argv[1] &&
  fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url));

if (isEntrypoint) {
  await main();
}
