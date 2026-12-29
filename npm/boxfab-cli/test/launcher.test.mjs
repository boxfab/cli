import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";

import {
  ensureBinary,
  parseSha256Sums,
  resolvePlatformTarget,
  verifySha256,
} from "../bin/boxfab.mjs";

test("resolvePlatformTarget maps supported platforms and rejects unsupported", () => {
  assert.equal(resolvePlatformTarget("linux", "x64").archive, "boxfab-linux-x86_64.tar.gz");
  assert.equal(resolvePlatformTarget("darwin", "arm64").archive, "boxfab-darwin-arm64.tar.gz");
  assert.equal(resolvePlatformTarget("darwin", "x64").archive, "boxfab-darwin-x86_64.tar.gz");
  assert.equal(resolvePlatformTarget("win32", "x64").archive, "boxfab-windows-x86_64.zip");
  assert.throws(() => resolvePlatformTarget("freebsd", "x64"), /Unsupported platform/);
});

test("parseSha256Sums and verifySha256 accept valid digest and reject tampered bytes", () => {
  const payload = Buffer.from("verified-boxfab-archive");
  const digest = createHash("sha256").update(payload).digest("hex");
  const parsed = parseSha256Sums(`${digest}  boxfab-linux-x86_64.tar.gz\n`);
  assert.equal(parsed.get("boxfab-linux-x86_64.tar.gz"), digest);

  assert.equal(verifySha256(payload, digest, "boxfab-linux-x86_64.tar.gz"), digest);
  assert.throws(
    () => verifySha256(Buffer.from("tampered"), digest, "boxfab-linux-x86_64.tar.gz"),
    /SHA-256 verification failed/,
  );
});

test("ensureBinary downloads, verifies SHA-256, caches, and executes archive binary", async (t) => {
  if (process.platform === "win32") {
    t.skip("tar.gz extraction smoke test runs on Unix hosts");
    return;
  }

  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "boxfab-npm-test-"));
  t.after(() => fs.rmSync(tmpRoot, { recursive: true, force: true }));

  const target = resolvePlatformTarget(process.platform, process.arch);
  const srcDir = path.join(tmpRoot, "src");
  fs.mkdirSync(srcDir, { recursive: true });
  const fakeBin = path.join(srcDir, target.binaryName);
  fs.writeFileSync(fakeBin, "#!/bin/sh\necho boxfab-1.0.0-ok\n", { mode: 0o755 });

  const archivePath = path.join(tmpRoot, target.archive);
  const tarRes = spawnSync("tar", ["-C", srcDir, "-czf", archivePath, target.binaryName], {
    encoding: "utf8",
  });
  assert.equal(tarRes.status, 0, tarRes.stderr);

  const archiveBytes = fs.readFileSync(archivePath);
  const sha256 = createHash("sha256").update(archiveBytes).digest("hex");
  let archiveRequests = 0;

  const server = http.createServer((req, res) => {
    if (req.url === "/SHA256SUMS.txt") {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${sha256}  ${target.archive}\n`);
      return;
    }
    if (req.url === `/${target.archive}`) {
      archiveRequests += 1;
      res.writeHead(200, { "Content-Type": "application/gzip" });
      res.end(archiveBytes);
      return;
    }
    res.writeHead(404);
    res.end("not found");
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());

  const { port } = server.address();
  const cacheDir = path.join(tmpRoot, "cache");
  const baseUrl = `http://127.0.0.1:${port}`;

  const binPath = await ensureBinary({
    version: "1.0.0",
    releaseBaseUrl: baseUrl,
    cacheDir,
    binaryOverride: "",
  });
  assert.equal(archiveRequests, 1);
  assert.ok(fs.existsSync(binPath));

  const runOut = spawnSync(binPath, [], { encoding: "utf8" });
  assert.equal(runOut.status, 0);
  assert.equal(runOut.stdout.trim(), "boxfab-1.0.0-ok");

  // Second call hits cache without re-downloading.
  const cachedPath = await ensureBinary({
    version: "1.0.0",
    releaseBaseUrl: baseUrl,
    cacheDir,
    binaryOverride: "",
  });
  assert.equal(cachedPath, binPath);
  assert.equal(archiveRequests, 1);
});
