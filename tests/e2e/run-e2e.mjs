#!/usr/bin/env node
/**
 * Self-contained E2E runner for CI and local dev:
 * 1. Runs `boardwright setup` + `boardwright dev seed --preset cars` into an isolated temp config
 * 2. Boots `boardwright serve` on a loopback port and waits for /readyz
 * 3. Runs Playwright Chromium tests + generates offline zero-CDN screenshot gallery
 * 4. Stops the server cleanly and exits with Playwright's exit code
 */
import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..", "..");
const binName = process.platform === "win32" ? "boardwright.exe" : "boardwright";
const candidates = [
  path.join(repoRoot, "target", "release", binName),
  path.join(repoRoot, "target", "debug", binName),
].filter((p) => fs.existsSync(p));
candidates.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
const binPath = process.env.BW_BIN || candidates[0];

if (!binPath) {
  console.error("Could not find compiled boardwright binary. Run `cargo build -p bw-cli` or set BW_BIN.");
  process.exit(1);
}

const dbUrl = process.env.DATABASE_URL;
if (!dbUrl) {
  console.error("DATABASE_URL must be set to a PostgreSQL database for E2E testing.");
  process.exit(1);
}

const port = Number(process.env.BW_E2E_PORT || 18099);
const baseUrl = `http://127.0.0.1:${port}`;
const adminUser = process.env.BW_E2E_ADMIN_USER || "e2eadmin";
const adminPass = process.env.BW_E2E_ADMIN_PASS || "E2eAdminPass123!";
const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "bw-e2e-"));
const cfgPath = path.join(tmpDir, "boardwright.toml");
const dataDir = path.join(tmpDir, "data");
fs.mkdirSync(dataDir, { recursive: true });

console.log(`[e2e] Using binary: ${binPath}`);
console.log(`[e2e] Running boardwright setup + dev seed --preset cars...`);

execFileSync(
  binPath,
  [
    "setup",
    "--config",
    cfgPath,
    "--database-url",
    dbUrl,
    "--site-name",
    "Boardwright E2E Forum",
    "--public-url",
    baseUrl,
    "--admin-user",
    adminUser,
    "--admin-email",
    "e2eadmin@example.invalid",
    "--admin-password",
    adminPass,
  ],
  { stdio: "inherit" }
);

execFileSync(
  binPath,
  ["dev", "seed", "--database-url", dbUrl, "--preset", "cars"],
  { stdio: "inherit" }
);

console.log(`[e2e] Starting boardwright serve on 127.0.0.1:${port}...`);
const server = spawn(
  binPath,
  ["serve", "--config", cfgPath, "--bind", `127.0.0.1:${port}`],
  {
    cwd: repoRoot,
    env: {
      ...process.env,
      BW__THEME__THEMES_DIR: path.join(repoRoot, "themes"),
      BW__STORAGE__DATA_DIR: dataDir,
      RUST_LOG: process.env.RUST_LOG || "warn",
    },
    stdio: "inherit",
  }
);

async function waitForReady() {
  for (let i = 0; i < 60; i++) {
    try {
      const res = await fetch(`${baseUrl}/readyz`);
      if (res.ok) return true;
    } catch (_) {}
    await new Promise((r) => setTimeout(r, 250));
  }
  return false;
}

let exitCode = 1;
try {
  const ready = await waitForReady();
  if (!ready) {
    throw new Error(`boardwright serve did not become ready at ${baseUrl}/readyz`);
  }
  console.log(`[e2e] Server ready at ${baseUrl}; running Playwright...`);

  const localPw = path.join(
    __dirname,
    "node_modules",
    ".bin",
    process.platform === "win32" ? "playwright.cmd" : "playwright"
  );
  const useLocalPw = fs.existsSync(localPw);
  const pwCmd = useLocalPw ? localPw : (process.platform === "win32" ? "npx.cmd" : "npx");
  const pwArgs = useLocalPw ? ["test"] : ["playwright", "test"];
  const pw = spawn(pwCmd, pwArgs, {
    cwd: __dirname,
    shell: process.platform === "win32",
    env: {
      ...process.env,
      BW_E2E_URL: baseUrl,
      BW_E2E_ADMIN_USER: adminUser,
      BW_E2E_ADMIN_PASS: adminPass,
    },
    stdio: "inherit",
  });

  exitCode = await new Promise((resolve) => {
    pw.on("close", (code) => resolve(code ?? 1));
  });
} finally {
  server.kill();
  try {
    execFileSync(process.execPath, [path.join(__dirname, "generate-gallery.mjs")], {
      cwd: __dirname,
      stdio: "inherit",
    });
  } catch (err) {
    console.error("[e2e] Failed to generate screenshot gallery:", err);
  }
  fs.rmSync(tmpDir, { recursive: true, force: true });
}

process.exit(exitCode);
