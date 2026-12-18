import fs from "node:fs";
import path from "node:path";
import { test, expect } from "@playwright/test";

const SHOTS_DIR = path.resolve(process.cwd(), "output/screenshots");
const MANIFEST_PATH = path.join(SHOTS_DIR, "manifest.json");
const ADMIN_USER = process.env.BW_E2E_ADMIN_USER || "e2eadmin";
const ADMIN_PASS = process.env.BW_E2E_ADMIN_PASS || "E2eAdminPass123!";
const BASE_URL = (process.env.BW_E2E_URL || "http://127.0.0.1:18099").replace(/\/$/, "");
const ALLOWED_HOST = new URL(BASE_URL).hostname;

fs.mkdirSync(SHOTS_DIR, { recursive: true });
const manifest = [];

async function snap(page, file, label, viewport) {
  await page.screenshot({ path: path.join(SHOTS_DIR, file), fullPage: true });
  manifest.push({ file, label, viewport, url: page.url() });
  fs.writeFileSync(MANIFEST_PATH, JSON.stringify(manifest, null, 2), "utf8");
}

function attachInvariants(page) {
  const pageErrors = [];
  const consoleErrors = [];
  const thirdParty = [];
  const httpErrors = [];

  page.on("pageerror", (err) => pageErrors.push(String(err)));
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("request", (req) => {
    try {
      const u = new URL(req.url());
      if ((u.protocol === "http:" || u.protocol === "https:") && u.hostname !== ALLOWED_HOST) {
        thirdParty.push(req.url());
      }
    } catch (_) {}
  });
  page.on("response", (res) => {
    if (res.status() >= 400) {
      httpErrors.push(`HTTP ${res.status()} ${res.request().method()} ${res.url()}`);
    }
  });

  return {
    assertClean() {
      expect(pageErrors, "no uncaught JS pageerror").toEqual([]);
      expect(consoleErrors, "no console.error").toEqual([]);
      expect(thirdParty, "zero third-party CDN/network requests").toEqual([]);
      expect(httpErrors, "no unexpected HTTP >= 400").toEqual([]);
    },
  };
}

async function loginAsAdmin(page) {
  await page.goto("/login", { waitUntil: "networkidle" });
  await page.fill("main form input[name='identifier']", ADMIN_USER);
  await page.fill("main form input[name='password']", ADMIN_PASS);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.endsWith("/login")),
    page.click("main form button[type='submit']"),
  ]);
  await page.waitForLoadState("networkidle");
}

test.describe("Boardwright real-browser E2E suite", () => {
  test("1. Guest home, footer local timezone clock, and zero-CDN invariants (Desktop + Mobile)", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await page.goto("/", { waitUntil: "networkidle" });
    const footerText = await page.locator("footer.bw-site-footer").innerText();
    expect(footerText).toContain("Boardwright v");
    expect(footerText).toMatch(/EST|EDT/);
    expect(footerText).not.toContain("UTC");

    await snap(page, "01-board-index-desktop.png", "Board Index (Guest Desktop)", "desktop");

    await page.goto("/login", { waitUntil: "networkidle" });
    await snap(page, "02-login-desktop.png", "Login Page (Desktop)", "desktop");

    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/", { waitUntil: "networkidle" });
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth
    );
    expect(overflow, "mobile board index should not overflow horizontally").toBeLessThanOrEqual(8);
    await snap(page, "03-board-index-mobile.png", "Board Index (Mobile 390x844)", "mobile");

    inv.assertClean();
    await ctx.close();
  });

  test("2. Authenticated topic creation, multi-quote, quick reply, reaction, bookmark & command palette", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // Command palette opens via button and filters results
    await page.click("[data-bw-open-palette]");
    await expect(page.locator("#bw-palette-dialog")).toBeVisible();
    await page.fill("#bw-palette-input", "Admin");
    await page.waitForTimeout(300);
    await expect(page.locator("#bw-palette-list")).toContainText("Admin");
    await page.click("[data-bw-close-palette]");
    await expect(page.locator("#bw-palette-dialog")).toBeHidden();

    // Category collapse toggle works
    const firstCollapse = page.locator("[data-bw-collapse-toggle]").first();
    if (await firstCollapse.count()) {
      await firstCollapse.click();
      await expect(firstCollapse).toHaveAttribute("aria-expanded", "false");
      await firstCollapse.click();
      await expect(firstCollapse).toHaveAttribute("aria-expanded", "true");
    }

    // Navigate into first board and create a new topic
    const firstBoardLink = page.locator("a[href*='/boards/']").first();
    await firstBoardLink.click();
    await page.waitForLoadState("networkidle");
    await snap(page, "04-board-view-desktop.png", "Board View (Desktop)", "desktop");

    await page.locator("a[href*='/new-topic']").first().click();
    await page.waitForLoadState("networkidle");
    await page.fill("input[name='title']", "Playwright E2E Interactive Thread");
    await page.fill("textarea[name='body_raw']", "Testing **Markdown**, quote, reactions, and @e2eadmin mention.");
    await Promise.all([
      page.waitForURL(/\/topics\/\d+/),
      page.click("main form button[type='submit']"),
    ]);
    await page.waitForLoadState("networkidle");
    await expect(page.locator("h1")).toContainText("Playwright E2E Interactive Thread");

    // Multi-quote button queues post and inserts into quick reply
    const mqBtn = page.locator("[data-bw-multiquote]").first();
    await mqBtn.click();
    const insertQuotesBtn = page.locator("[data-bw-insert-quotes]");
    await expect(insertQuotesBtn).toBeVisible();
    await insertQuotesBtn.click();
    const replyBox = page.locator("#quick-reply textarea[name='body_raw']");
    await expect(replyBox).toHaveValue(/>/);

    // Post quick reply
    const curVal = await replyBox.inputValue();
    await replyBox.fill(`${curVal}\n\nVerified quick reply from Playwright!`);
    await Promise.all([
      page.waitForLoadState("networkidle"),
      page.click("#quick-reply button[type='submit']"),
    ]);
    await expect(page.locator(".bw-post-body").last()).toContainText("Verified quick reply from Playwright!");

    // Toggle reaction pill via JS fetch handler
    const firstRxBtn = page.locator("[data-bw-reaction-form] button").first();
    if (await firstRxBtn.count()) {
      const beforeCount = Number(await firstRxBtn.locator("[data-bw-rx-count]").innerText());
      await firstRxBtn.click();
      await expect(firstRxBtn.locator("[data-bw-rx-count]")).toHaveText(String(beforeCount + 1));
    }

    // Toggle bookmark
    const bmBtn = page.locator("form[action*='/plugins/bookmarks/toggle'] button").first();
    if (await bmBtn.count()) {
      await Promise.all([page.waitForLoadState("networkidle"), bmBtn.click()]);
      await expect(page.locator("form[action*='/plugins/bookmarks/toggle'] button").first()).toContainText("Bookmarked");
    }

    await snap(page, "05-topic-view-desktop.png", "Topic View with Reply & Reactions (Desktop)", "desktop");

    // Mobile topic view check
    await page.setViewportSize({ width: 390, height: 844 });
    await snap(page, "06-topic-view-mobile.png", "Topic View (Mobile 390x844)", "mobile");

    inv.assertClean();
    await ctx.close();
  });

  test("3. Profile empty-field regression (BP-001), retro-bbs theme, and admin dashboard", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // BP-001 regression: empty avatar_url must be "" (never "None") and save cleanly
    await page.goto("/settings/profile", { waitUntil: "networkidle" });
    const avatarVal = await page.locator("input[name='avatar_url']").inputValue();
    expect(avatarVal).not.toBe("None");
    await page.fill("input[name='custom_title']", "QA Engineer");
    await Promise.all([
      page.waitForLoadState("networkidle"),
      page.click("main form button[type='submit']"),
    ]);
    await expect(page.locator("input[name='custom_title']")).toHaveValue("QA Engineer");
    await snap(page, "07-settings-profile-desktop.png", "Settings Profile (BP-001 Verified)", "desktop");

    // Switch personal theme preference to retro-bbs and verify rendering
    await page.goto("/settings/preferences", { waitUntil: "networkidle" });
    const themeSel = page.locator("select[name='theme_id']");
    if (await themeSel.count()) {
      await themeSel.selectOption("retro-bbs");
      await Promise.all([
        page.waitForLoadState("networkidle"),
        page.click("main form button[type='submit']"),
      ]);
      await page.goto("/", { waitUntil: "networkidle" });
      await expect(page.locator("html")).toHaveAttribute("data-theme-id", "retro-bbs");
      await snap(page, "08-retro-bbs-desktop.png", "Retro-BBS Theme (Desktop)", "desktop");
    }

    // Admin dashboard remains isolated on default theme
    await page.goto("/admin", { waitUntil: "networkidle" });
    await expect(page.locator("html")).toHaveAttribute("data-theme-id", "default");
    await snap(page, "09-admin-dashboard-desktop.png", "Admin Dashboard (Default Theme Isolated)", "desktop");

    inv.assertClean();
    await ctx.close();
  });
});
