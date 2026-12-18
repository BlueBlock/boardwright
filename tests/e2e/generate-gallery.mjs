#!/usr/bin/env node
/**
 * Generates a self-contained, zero-CDN offline HTML screenshot gallery
 * (output/screenshots/index.html) with thumbnails, full-size lightbox,
 * desktop/mobile viewport filters, and Playwright run metrics.
 */
import fs from "node:fs";
import path from "node:path";

const outDir = path.resolve(process.cwd(), "output");
const shotsDir = path.join(outDir, "screenshots");
const manifestPath = path.join(shotsDir, "manifest.json");
const resultsPath = path.join(outDir, "results.json");

fs.mkdirSync(shotsDir, { recursive: true });

const shots = fs.existsSync(manifestPath)
  ? JSON.parse(fs.readFileSync(manifestPath, "utf8"))
  : [];

let metrics = { total: 0, passed: 0, failed: 0, skipped: 0, durationMs: 0 };
if (fs.existsSync(resultsPath)) {
  const report = JSON.parse(fs.readFileSync(resultsPath, "utf8"));
  const stats = report.stats || {};
  metrics = {
    total: (stats.expected || 0) + (stats.unexpected || 0) + (stats.skipped || 0) + (stats.flaky || 0),
    passed: (stats.expected || 0) + (stats.flaky || 0),
    failed: stats.unexpected || 0,
    skipped: stats.skipped || 0,
    durationMs: Math.round(stats.duration || 0),
  };
}

function esc(s) {
  return String(s ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

const cardsHtml = shots
  .map(
    (s, idx) => `
    <article class="card" data-viewport="${esc(s.viewport)}">
      <button class="thumb-btn" type="button" data-idx="${idx}" aria-label="Open ${esc(s.label)}">
        <img src="${esc(s.file)}" alt="${esc(s.label)}" loading="lazy">
      </button>
      <div class="meta">
        <span class="badge badge--${esc(s.viewport)}">${esc(s.viewport)}</span>
        <strong class="title">${esc(s.label)}</strong>
        <code class="url">${esc(s.url)}</code>
      </div>
    </article>`
  )
  .join("\n");

const html = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Boardwright E2E Visual Screenshot Gallery</title>
  <style>
    :root { --bg: #0f172a; --panel: #1e293b; --border: #334155; --text: #f1f5f9; --muted: #94a3b8; --accent: #38bdf8; --ok: #22c55e; --bad: #ef4444; }
    * { box-sizing: border-box; }
    body { margin: 0; font-family: system-ui, -apple-system, Segoe UI, Roboto, sans-serif; background: var(--bg); color: var(--text); }
    header { padding: 18px 24px; border-bottom: 1px solid var(--border); background: var(--panel); display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 12px; }
    h1 { margin: 0; font-size: 1.25rem; }
    .metrics { display: flex; gap: 12px; flex-wrap: wrap; font-size: 0.9rem; }
    .metric { padding: 4px 10px; border-radius: 6px; background: #0f172a; border: 1px solid var(--border); }
    .metric--ok { color: var(--ok); }
    .metric--bad { color: var(--bad); }
    .toolbar { padding: 12px 24px; display: flex; gap: 8px; align-items: center; }
    .btn { background: var(--panel); color: var(--text); border: 1px solid var(--border); padding: 6px 12px; border-radius: 6px; cursor: pointer; font-size: 0.9rem; }
    .btn.active { border-color: var(--accent); color: var(--accent); }
    .grid { padding: 12px 24px 36px; display: grid; grid-template-columns: repeat(auto-fill, minmax(320px, 1fr)); gap: 16px; }
    .card { background: var(--panel); border: 1px solid var(--border); border-radius: 8px; overflow: hidden; display: flex; flex-direction: column; }
    .card[hidden] { display: none; }
    .thumb-btn { border: 0; padding: 0; margin: 0; background: #020617; cursor: zoom-in; display: block; width: 100%; height: 220px; overflow: hidden; }
    .thumb-btn img { width: 100%; height: 100%; object-fit: cover; object-position: top; display: block; }
    .meta { padding: 10px 12px; display: grid; gap: 4px; }
    .title { font-size: 0.95rem; }
    .url { font-size: 0.78rem; color: var(--muted); word-break: break-all; }
    .badge { display: inline-block; width: fit-content; font-size: 0.72rem; text-transform: uppercase; letter-spacing: 0.04em; padding: 2px 7px; border-radius: 999px; border: 1px solid var(--border); }
    .badge--desktop { color: #38bdf8; border-color: #0284c7; }
    .badge--mobile { color: #a78bfa; border-color: #7c3aed; }
    dialog.lightbox { max-width: 96vw; max-height: 94vh; background: #020617; color: var(--text); border: 1px solid var(--border); border-radius: 8px; padding: 12px; }
    dialog.lightbox::backdrop { background: rgba(2, 6, 23, 0.85); }
    .lb-head { display: flex; justify-content: space-between; align-items: center; gap: 12px; margin-bottom: 10px; }
    .lb-img { max-width: 92vw; max-height: 82vh; display: block; margin: 0 auto; object-fit: contain; }
  </style>
</head>
<body>
  <header>
    <div>
      <h1>Boardwright E2E Visual Screenshot Gallery</h1>
      <div style="color: var(--muted); font-size: 0.85rem;">Generated ${esc(new Date().toISOString())} &middot; 100% Offline (Zero Third-Party CDNs)</div>
    </div>
    <div class="metrics">
      <span class="metric">Tests: <strong>${metrics.total}</strong></span>
      <span class="metric metric--ok">Passed: <strong>${metrics.passed}</strong></span>
      <span class="metric ${metrics.failed > 0 ? "metric--bad" : ""}">Failed: <strong>${metrics.failed}</strong></span>
      <span class="metric">Duration: <strong>${(metrics.durationMs / 1000).toFixed(1)}s</strong></span>
      <span class="metric">Screenshots: <strong>${shots.length}</strong></span>
    </div>
  </header>

  <div class="toolbar">
    <button class="btn active" type="button" data-filter="all">All (${shots.length})</button>
    <button class="btn" type="button" data-filter="desktop">Desktop (${shots.filter((s) => s.viewport === "desktop").length})</button>
    <button class="btn" type="button" data-filter="mobile">Mobile (${shots.filter((s) => s.viewport === "mobile").length})</button>
  </div>

  <main class="grid" id="gallery">
    ${cardsHtml || '<p style="color: var(--muted);">No screenshots captured yet.</p>'}
  </main>

  <dialog class="lightbox" id="lightbox">
    <div class="lb-head">
      <strong id="lb-title"></strong>
      <div style="display:flex; gap:6px;">
        <button class="btn" type="button" id="lb-prev">Prev</button>
        <button class="btn" type="button" id="lb-next">Next</button>
        <button class="btn" type="button" id="lb-close">Close (Esc)</button>
      </div>
    </div>
    <img class="lb-img" id="lb-img" alt="">
  </dialog>

  <script>
    (function () {
      const shots = ${JSON.stringify(shots)};
      const cards = Array.from(document.querySelectorAll(".card"));
      const filters = Array.from(document.querySelectorAll("[data-filter]"));
      const dlg = document.getElementById("lightbox");
      const lbImg = document.getElementById("lb-img");
      const lbTitle = document.getElementById("lb-title");
      let currentIdx = 0;

      function openIdx(idx) {
        if (!shots.length) return;
        currentIdx = (idx + shots.length) % shots.length;
        const s = shots[currentIdx];
        lbImg.src = s.file;
        lbImg.alt = s.label;
        lbTitle.textContent = "[" + s.viewport + "] " + s.label + " — " + s.url;
        if (!dlg.open) dlg.showModal();
      }

      filters.forEach((btn) => {
        btn.addEventListener("click", () => {
          const val = btn.dataset.filter;
          filters.forEach((b) => b.classList.toggle("active", b === btn));
          cards.forEach((c) => {
            c.hidden = val !== "all" && c.dataset.viewport !== val;
          });
        });
      });

      document.querySelectorAll(".thumb-btn").forEach((btn) => {
        btn.addEventListener("click", () => openIdx(Number(btn.dataset.idx)));
      });
      document.getElementById("lb-prev").addEventListener("click", () => openIdx(currentIdx - 1));
      document.getElementById("lb-next").addEventListener("click", () => openIdx(currentIdx + 1));
      document.getElementById("lb-close").addEventListener("click", () => dlg.close());
      document.addEventListener("keydown", (e) => {
        if (!dlg.open) return;
        if (e.key === "ArrowLeft") openIdx(currentIdx - 1);
        if (e.key === "ArrowRight") openIdx(currentIdx + 1);
      });
    })();
  </script>
</body>
</html>
`;

const galleryFile = path.join(shotsDir, "index.html");
fs.writeFileSync(galleryFile, html, "utf8");
console.log(`Wrote offline screenshot gallery: ${galleryFile} (${shots.length} screenshots)`);
