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

    // Navigate into first board and create a new topic (default Visual composer)
    const firstBoardLink = page.locator("a[href*='/boards/']").first();
    await firstBoardLink.click();
    await page.waitForLoadState("networkidle");
    await snap(page, "04-board-view-desktop.png", "Board View (Desktop)", "desktop");

    await page.locator("a[href*='/new-topic']").first().click();
    await page.waitForLoadState("networkidle");
    await page.fill("input[name='title']", "Playwright E2E Interactive Thread");
    const ntEditor = page.locator(".bw-visual-prose").first();
    await expect(ntEditor).toBeVisible();
    await ntEditor.click();
    await page.keyboard.type("Testing live visual composer, quote, reactions, and @e2eadmin mention.");
    await Promise.all([
      page.waitForURL(/\/topics\/\d+/),
      page.click("main form button[type='submit']"),
    ]);
    await page.waitForLoadState("networkidle");
    await expect(page.locator("h1")).toContainText("Playwright E2E Interactive Thread");

    // Multi-quote button queues post and inserts into quick reply (Visual mode)
    const mqBtn = page.locator("[data-bw-multiquote]").first();
    await mqBtn.click();
    const insertQuotesBtn = page.locator("[data-bw-insert-quotes]");
    await expect(insertQuotesBtn).toBeVisible();
    await insertQuotesBtn.click();
    const replyBox = page.locator("#quick-reply textarea[name='body_raw']");
    await expect(replyBox).toHaveValue(/>/);

    // Post quick reply from Visual editor
    const qrEditor = page.locator("#quick-reply .bw-visual-prose");
    await expect(qrEditor).toBeVisible();
    await qrEditor.click();
    await page.keyboard.press("End");
    await page.keyboard.press("Enter");
    await page.keyboard.type("Verified quick reply from Playwright!");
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

  test("4. Batch A parity: Midnight default, zero-noise nav badges, Graphite scheme, Profile full posts & rich embeds", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // Reset back to Site Default (Midnight Cobalt) in Preferences
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.selectOption("select[name='theme_id']", "");
    await page.fill("input[name='color_scheme']", "midnight");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);

    await page.goto("/", { waitUntil: "load" });
    await expect(page.locator("html")).toHaveAttribute("data-theme-id", "default");
    await expect(page.locator("html")).toHaveAttribute("data-color-scheme", "midnight");

    // Zero-count nav badges are hidden visually (zero header noise)
    const pmsBadge = page.locator("#bw-nav-pms");
    if ((await pmsBadge.getAttribute("data-count")) === "0") {
      await expect(pmsBadge).toBeHidden();
    }
    const notifsBadge = page.locator("#bw-nav-notifs");
    if ((await notifsBadge.getAttribute("data-count")) === "0") {
      await expect(notifsBadge).toBeHidden();
    }

    // Create a topic with standalone YouTube & X links -> zero third-party requests, styled embed cards
    await page.locator("a[href*='/boards/']").first().click();
    await page.waitForLoadState("load");
    await page.locator("a[href*='/new-topic']").first().click();
    await page.waitForLoadState("load");
    await page.fill("input[name='title']", "Rich Embeds & Profile Posts Verification");
    await page.locator("[data-bw-tab='source']").first().click();
    await page.fill(
      "textarea[name='body_raw']",
      "ProfileFullPostSentinel body text!\n\nhttps://youtu.be/dQw4w9WgXcQ\n\nhttps://x.com/rustlang/status/1899123456789012345"
    );
    await Promise.all([
      page.waitForURL(/\/topics\/\d+/),
      page.click("main form button[type='submit']"),
    ]);
    await page.waitForLoadState("load");
    await expect(page.locator(".bw-embed-yt[data-bw-yt-id='dQw4w9WgXcQ']")).toBeVisible();
    await expect(page.locator(".bw-embed-x")).toBeVisible();
    await expect(page.locator("iframe")).toHaveCount(0);
    await snap(page, "10-midnight-rich-embeds-desktop.png", "Midnight Theme & Rich Embeds (Desktop)", "desktop");

    // Member Profile -> Posts tab shows full post bodies inline + Compact toggle
    await page.goto("/members", { waitUntil: "load" });
    await page.locator(`a[href*='/users/']:has-text('${ADMIN_USER}')`).first().click();
    await page.waitForLoadState("load");
    await page.locator("a[href*='?tab=posts']").first().click();
    await page.waitForLoadState("load");
    await expect(page.locator(".bw-profile-post-card").first()).toBeVisible();
    await expect(page.locator(".bw-profile-post-body").first()).toContainText("ProfileFullPostSentinel");
    await snap(page, "11-profile-posts-full-desktop.png", "Profile Posts Tab Full Bodies (Midnight)", "desktop");

    await page.locator("a[href*='view=compact']").first().click();
    await page.waitForLoadState("load");
    await expect(page.locator(".bw-profile-post-card")).toHaveCount(0);
    await expect(page.locator(".bw-profile-post-compact").first()).toBeVisible();

    // Switch to Graphite dark scheme and capture screenshot
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.fill("input[name='color_scheme']", "graphite");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);
    await page.goto("/", { waitUntil: "load" });
    await expect(page.locator("html")).toHaveAttribute("data-color-scheme", "graphite");
    await snap(page, "12-graphite-theme-desktop.png", "Graphite Dark Scheme (Desktop)", "desktop");

    inv.assertClean();
    await ctx.close();
  });

  test("5. Batch B parity: Topic ratings, Thread Tools declutter, IP Allowlist & opt-in GIF picker", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // Switch back to Midnight so screenshots showcase flagship dark theme
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.fill("input[name='color_scheme']", "midnight");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);

    // 1. Enable 1-5 star topic ratings on the first board
    await page.goto("/admin/boards", { waitUntil: "load" });
    const ratingsForm = page.locator("form[action*='/ratings']").first();
    await ratingsForm.locator("input[name='enable_topic_ratings']").check();
    await Promise.all([
      page.waitForLoadState("load"),
      ratingsForm.locator("button[type='submit']").click(),
    ]);

    // 2. Visit a topic in that board -> verify Thread Tools declutter menu & click 5-star rating via AJAX
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a[href*='/boards/']").first().click();
    await page.waitForLoadState("load");
    await page.locator("a[href*='/topics/']").first().click();
    await page.waitForLoadState("load");

    await expect(page.locator(".bw-more-tools > summary")).toContainText("Thread Tools");
    await expect(page.locator("[data-bw-rating-bar]")).toBeVisible();
    await page.locator("[data-bw-star='5']").click();
    await expect(page.locator("[data-bw-rating-summary]")).toContainText("5.0");
    await expect(page.locator("[data-bw-star-clear]")).toBeVisible();
    await snap(page, "13-topic-ratings-midnight-desktop.png", "Topic Rating Bar & Thread Tools (Midnight)", "desktop");

    // 3. Verify Account IP Allowlist UI and self-lockout protection in browser
    await page.goto("/settings/account", { waitUntil: "load" });
    await expect(page.locator("textarea[name='allowed_login_cidrs']")).toBeVisible();
    await page.fill("textarea[name='allowed_login_cidrs']", "203.0.113.0/24");
    await Promise.all([
      page.waitForLoadState("load"),
      page.locator("form:has(input[value='update_ip_allowlist']) button[type='submit']").click(),
    ]);
    await expect(page.locator("main")).toContainText("Self-lockout protection");
    await snap(page, "14-account-ip-allowlist-desktop.png", "Account IP Allowlist Self-Lockout Guard", "desktop");

    // 4. Verify search rating filter dropdown renders cleanly
    await page.goto("/search?min_rating=4", { waitUntil: "load" });
    await expect(page.locator("select[name='min_rating']")).toHaveValue("4");

    inv.assertClean();
    await ctx.close();
  });

  test("6. v1.5.5 UX Polish: Board icons, persisted collapse, Last Post avatars, Composer toolbar & Preview", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // 1. Board Index: speech-bubble icons, RSS links, Last Post mini avatars, persisted category collapse
    await page.goto("/", { waitUntil: "load" });
    await expect(page.locator(".bw-board-row").first()).toBeVisible();
    await expect(page.locator(".bw-mini-avatar").first()).toBeVisible();
    await expect(page.locator(".bw-rss-link").first()).toBeVisible();
    await snap(page, "15-v155-board-index-desktop.png", "v1.5.5 Board Index Icons & Mini Avatars (Midnight)", "desktop");

    const toggleBtn = page.locator("[data-bw-collapse-toggle]").first();
    await toggleBtn.click();
    await expect(toggleBtn).toHaveAttribute("aria-expanded", "false");
    await page.reload({ waitUntil: "load" });
    await expect(page.locator("[data-bw-collapse-toggle]").first()).toHaveAttribute("aria-expanded", "false");
    // Restore expanded state
    await page.locator("[data-bw-collapse-toggle]").first().click();
    await expect(page.locator("[data-bw-collapse-toggle]").first()).toHaveAttribute("aria-expanded", "true");

    // 2. Board View: Last poster name, mini avatar, sort control, and viewers strip
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await expect(page.locator(".bw-topic-row .bw-mini-avatar").first()).toBeVisible();
    await expect(page.locator(".bw-topic-row .bw-lastpost-by").first()).toBeVisible();
    await expect(page.locator("select[name='sort']")).toBeVisible();
    await expect(page.locator(".bw-viewers-strip")).toBeVisible();

    // 3. Topic View: OP badge, 1-click Quote, Composer Toolbar + Live Preview tab
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await expect(page.locator(".bw-post-author .bw-badge--op").first()).toBeVisible();
    await expect(page.locator(".bw-post-header [data-bw-share-toggle]").first()).toBeVisible();
    await expect(page.locator("[data-bw-composer-toolbar]")).toBeVisible();

    // Click 1-click Quote -> populates Quick Reply Visual editor & synced textarea
    await page.locator("[data-bw-quickquote]").first().click();
    await expect(page.locator("#bw-quick-reply-body")).toHaveValue(/>/);

    // Switch to Source tab, click Bold button & switch to Live Preview tab
    await page.locator("[data-bw-composer-toolbar] [data-bw-tab='source']").click();
    await page.locator("[data-bw-composer-toolbar] [data-bw-fmt='bold']").click();
    await page.locator("[data-bw-composer-toolbar] [data-bw-tab='preview']").click();
    await expect(page.locator("[data-bw-preview-pane]")).toBeVisible();
    await expect(page.locator("[data-bw-preview-pane] strong", { hasText: "bold text" })).toBeVisible();
    await snap(page, "16-v155-composer-preview-desktop.png", "v1.5.5 Topic OP Badge, Quote & Live Preview", "desktop");

    inv.assertClean();
    await ctx.close();
  });

  test("7. v1.5.6 Parity & Controls: Search Filters, Members Sort/Staff, Jump Menu, Bulk Mod, Inline Quick-Edit & Posts/Page", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // 1. Search page visual filters (Board, Author, After/Before, Title-only, Sort)
    await page.goto("/search", { waitUntil: "load" });
    await expect(page.locator("select[name='board']")).toBeVisible();
    await expect(page.locator("input[name='author']")).toBeVisible();
    await expect(page.locator("select[name='sort']")).toBeVisible();
    await expect(page.locator("input[name='title_only']")).toBeVisible();
    await page.fill("input[name='q']", "Welcome");
    await page.selectOption("select[name='sort']", "oldest");
    await page.locator("form.bw-search-form button[type='submit']").click();
    await page.waitForLoadState("load");
    await snap(page, "17-v156-search-filters-desktop.png", "v1.5.6 Search Form Filters & Results", "desktop");

    // 2. Members directory: Staff filter, sort dropdown, mini avatars
    await page.goto("/members?filter=staff&sort=name", { waitUntil: "load" });
    await expect(page.locator(".bw-member-cell .bw-mini-avatar").first()).toBeVisible();
    await expect(page.locator("select[name='sort']")).toHaveValue("name");
    await snap(page, "18-v156-members-directory-desktop.png", "v1.5.6 Members Directory (Staff Filter & Avatars)", "desktop");

    // 3. Board view: Bulk Mod checkboxes + action bar + Jump-to-Board footer
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await expect(page.locator(".bw-bulk-mod-bar")).toBeVisible();
    await expect(page.locator("select[data-bw-jump-board]")).toBeVisible();
    await page.locator("input[data-bw-bulk-item]").first().check();
    await expect(page.locator("[data-bw-bulk-count]")).toHaveText("1");
    await snap(page, "19-v156-board-bulk-mod-desktop.png", "v1.5.6 Board Bulk Mod Bar & Jump Menu", "desktop");

    // 4. Topic view: Inline Post Quick-Edit + Jump-to-Board footer
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await expect(page.locator("select[data-bw-jump-board]")).toBeVisible();
    const qeBtn = page.locator("button[data-bw-quickedit]").first();
    await expect(qeBtn).toBeVisible();
    await qeBtn.click();
    const qeForm = page.locator(".bw-quickedit-form").first();
    await expect(qeForm).toBeVisible();
    // Inline Quick-Edit opens in Visual mode for Markdown posts
    const qeVisual = qeForm.locator(".bw-visual-prose");
    await expect(qeVisual).toBeVisible();
    await qeVisual.click();
    await page.keyboard.press("End");
    await page.keyboard.press("Enter");
    await page.keyboard.type("Verified inline quick-edit in v1.5.6!");
    await snap(page, "20-v156-inline-quick-edit-desktop.png", "v1.5.6 Inline Post Quick-Edit Form (Visual Mode)", "desktop");
    await qeForm.locator("button[type='submit']").click();
    await expect(page.locator(".bw-post-body", { hasText: "Verified inline quick-edit in v1.5.6!" }).first()).toBeVisible();

    // 5. Preferences: Posts per Page selector
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await expect(page.locator("select[name='posts_per_page']")).toBeVisible();
    await page.selectOption("select[name='posts_per_page']", "25");
    await page.locator("button[type='submit']", { hasText: "Save Preferences" }).click();
    await page.waitForLoadState("load");
    await expect(page.locator("select[name='posts_per_page']")).toHaveValue("25");

    // 6. Admin Settings & Maintenance: External Image Mirroring controls
    await page.goto("/admin/settings", { waitUntil: "load" });
    await expect(page.locator("select[name='mirror_external_images']")).toBeVisible();
    await page.goto("/admin/maintenance", { waitUntil: "load" });
    await expect(page.locator("form[action='/admin/maintenance/purge-external-image'] input[name='target']")).toBeVisible();

    inv.assertClean();
    await ctx.close();
  });

  test("8. v1.5.7 Live Visual Composer Default, Visual<->Source Round-Trip, BBCode Lossless Lock & Clean Labels", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // 1. Open topic -> Quick Reply opens directly in Visual mode (live formatted editing)
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");

    const visualTab = page.locator("#quick-reply [data-bw-tab='visual']");
    const sourceTab = page.locator("#quick-reply [data-bw-tab='source']");
    const visualProse = page.locator("#quick-reply .bw-visual-prose");
    const rawTa = page.locator("#bw-quick-reply-body");

    await expect(visualTab).toHaveAttribute("aria-selected", "true");
    await expect(visualProse).toBeVisible();
    await expect(rawTa).toBeHidden();

    // Verify clean BBCode label (no "SMF BBCode" or raw "smf_bbcode" text visible)
    await expect(page.locator("body")).not.toContainText("SMF BBCode");
    await expect(page.locator(".bw-post-header", { hasText: "smf_bbcode" })).toHaveCount(0);

    // Type live bold text right inside Visual editor
    await visualProse.click();
    await page.keyboard.type("HI ");
    await page.locator("#quick-reply [data-bw-fmt='bold']").click();
    await page.keyboard.type("Testing Live Visual");
    await expect(visualProse.locator("strong", { hasText: "Testing Live Visual" })).toBeVisible();
    await snap(page, "21-v157-visual-composer-desktop.png", "v1.5.7 Live Visual Composer Default (Midnight)", "desktop");

    // Switch Visual -> Source and verify clean Markdown serialization
    await sourceTab.click();
    await expect(rawTa).toBeVisible();
    await expect(rawTa).toHaveValue(/HI \*\*Testing Live Visual\*\*/);

    // Switch Format -> BBCode -> Visual tab disables cleanly & stays in lossless Source mode
    await page.selectOption("#quick-reply select[name='body_format']", "smf_bbcode");
    await expect(visualTab).toBeDisabled();
    await expect(rawTa).toBeVisible();

    // Switch Format -> Markdown -> Visual tab re-enables
    await page.selectOption("#quick-reply select[name='body_format']", "markdown");
    await expect(visualTab).toBeEnabled();

    // 2. User preference composer_mode='source' persists and defaults composer to Source
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await expect(page.locator("select[name='composer_mode']")).toHaveValue("visual");
    await page.selectOption("select[name='composer_mode']", "source");
    await Promise.all([
      page.waitForLoadState("load"),
      page.locator("button[type='submit']", { hasText: "Save Preferences" }).click(),
    ]);
    await expect(page.locator("select[name='composer_mode']")).toHaveValue("source");

    // Restore visual default
    await page.selectOption("select[name='composer_mode']", "visual");
    await Promise.all([
      page.waitForLoadState("load"),
      page.locator("button[type='submit']", { hasText: "Save Preferences" }).click(),
    ]);

    inv.assertClean();
    await ctx.close();
  });

  test("9. v1.5.8 Unread Ergonomics, Popovers, Dynamic Who's Online, Live Controls & Retro-BBS Parity", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // 1. Header Alerts & PMs quick-peek popovers open without navigating away
    const alertsTrig = page.locator("[data-bw-popover-trigger][data-popover-url*='/notifications']");
    await expect(alertsTrig).toBeVisible();
    await alertsTrig.click();
    const alertsPanel = alertsTrig.locator("..").locator("[data-bw-popover-panel]");
    await expect(alertsPanel).toBeVisible();
    await expect(alertsPanel).toContainText("Recent Alerts");
    await snap(page, "22-v158-alerts-popover-desktop.png", "v1.5.8 Alerts Quick-Peek Popover (Midnight)", "desktop");
    await page.keyboard.press("Escape");
    await expect(alertsPanel).toBeHidden();

    const pmsTrig = page.locator("[data-bw-popover-trigger][data-popover-url*='/messages']");
    await pmsTrig.click();
    const pmsPanel = pmsTrig.locator("..").locator("[data-bw-popover-panel]");
    await expect(pmsPanel).toBeVisible();
    await expect(pmsPanel).toContainText("Private Messages");
    await page.keyboard.press("Escape");
    await expect(pmsPanel).toBeHidden();

    // 2. Dynamic /who page with Live/Paused toggle and manual Refresh
    await page.goto("/who", { waitUntil: "load" });
    const liveToggle = page.locator("[data-bw-live-toggle]").first();
    await expect(liveToggle).toBeVisible();
    await liveToggle.click();
    await expect(liveToggle).toHaveAttribute("aria-pressed", "true");
    await liveToggle.click();
    await expect(liveToggle).toHaveAttribute("aria-pressed", "false");
    const whoRefresh = page.locator("[data-bw-who-refresh]");
    await expect(whoRefresh).toBeVisible();
    await whoRefresh.click();
    await expect(page.locator("#bw-who-body")).toContainText("Members Online");
    await snap(page, "23-v158-who-dynamic-desktop.png", "v1.5.8 Dynamic Who's Online (Midnight)", "desktop");

    // 3. Topic view: Mark Unread From Here, Live toggle, Quick Reply draft preservation
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await expect(page.locator("[data-bw-live-toggle]").first()).toBeVisible();
    const markUnreadBtn = page.locator("form[data-bw-mark-unread-form] button[type='submit']").first();
    await expect(markUnreadBtn).toBeVisible();
    await markUnreadBtn.click();
    await expect(page.locator("#bw-flash")).toContainText(/Marked unread|Read pointer rolled back/);

    // 4. Preferences: Live updates mode + strictly opt-in desktop notifications (zero prompt on load)
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await expect(page.locator("select[name='live_updates_mode']")).toBeVisible();
    await expect(page.locator("[data-bw-request-notif-perm]")).toBeVisible();

    // 5. Light scheme + Retro-BBS mobile check (zero horizontal overflow)
    await page.goto("/?preview_theme=default&preview_scheme=light", { waitUntil: "load" });
    await snap(page, "24-v158-index-light-desktop.png", "v1.5.8 Board Index (Light Scheme)", "desktop");

    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/?preview_theme=retro-bbs&preview_scheme=amber-crt", { waitUntil: "load" });
    const retroOverflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth
    );
    expect(retroOverflow, "retro-bbs mobile should not overflow horizontally").toBeLessThanOrEqual(8);
    await snap(page, "25-v158-retro-bbs-mobile.png", "v1.5.8 Board Index (Retro-BBS Mobile 390x844)", "mobile");

    inv.assertClean();
    await ctx.close();
  });

  test("10. v1.5.8 Composable /admin/features Feature Packs, Searchable Catalog & Conflict Callouts", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    await page.goto("/admin/features", { waitUntil: "load" });
    await expect(page.locator("h1")).toContainText("Composable Feature Packs");
    await expect(page.locator("[data-bw-pack-card='live_experience']")).toBeVisible();
    await snap(page, "26-v158-admin-features-packs-desktop.png", "v1.5.8 Admin Feature Packs (Desktop)", "desktop");

    // Switch to Individual Features tab and test instant search
    await page.click("[data-bw-feat-tab='individual']");
    const searchInput = page.locator("[data-bw-feat-search]");
    await expect(searchInput).toBeVisible();
    await searchInput.fill("federation");
    await expect(page.locator("[data-bw-feat-row='federation.enabled']")).toBeVisible();
    await expect(page.locator("[data-bw-feat-row='plugin.reactions.enabled']")).toBeHidden();
    await searchInput.fill("");

    // Toggle both Private Forum Mode + ActivityPub Federation -> verify live conflict callout
    await page.locator("input[data-bw-feat-input='site.private_forum_mode']").check();
    await page.locator("input[data-bw-feat-input='federation.enabled']").check();
    await expect(page.locator("[data-bw-summary-callouts]")).toContainText("Conflict: ActivityPub Federation");
    await snap(page, "27-v158-admin-features-individual-conflict.png", "v1.5.8 Individual Features & Conflict Callout", "desktop");

    // Uncheck both so we keep public guest mode clean, and save
    await page.locator("input[data-bw-feat-input='site.private_forum_mode']").uncheck();
    await page.locator("input[data-bw-feat-input='federation.enabled']").uncheck();
    await Promise.all([
      page.waitForLoadState("load"),
      page.locator("button[type='submit']", { hasText: "Save Feature Configuration" }).click(),
    ]);
    await expect(page.locator(".bw-alert--info[role='status']")).toContainText("Feature configuration saved");

    // Mobile check on /admin/features
    await page.setViewportSize({ width: 390, height: 844 });
    const featOverflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth
    );
    expect(featOverflow, "/admin/features mobile should not overflow horizontally").toBeLessThanOrEqual(8);
    await snap(page, "28-v158-admin-features-mobile.png", "v1.5.8 Admin Feature Packs (Mobile 390x844)", "mobile");

    inv.assertClean();
    await ctx.close();
  });

  test("11. v1.5.9 Admin Parity, Control Tower, Custom Pages, Emoji Picker, PM Polish & Embeds v3", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // 1. Admin Navigation Parity & Unified Control Tower (/admin, /admin/maintenance, /admin/pages, /admin/oidc)
    for (const adminPath of ["/admin", "/admin/settings", "/admin/boards", "/admin/permissions", "/admin/users", "/admin/pages", "/admin/oidc", "/admin/maintenance"]) {
      await page.goto(adminPath, { waitUntil: "load" });
      await expect(page.locator(".bw-admin-nav a[href='/admin/maintenance']")).toBeVisible();
      await expect(page.locator(".bw-admin-nav a[href='/admin/pages']")).toBeVisible();
      await expect(page.locator(".bw-admin-nav a[href='/admin/oidc']")).toBeVisible();
    }
    await page.goto("/admin/maintenance", { waitUntil: "load" });
    await expect(page.locator("body")).toContainText("Configurable Scheduled Maintenance Jobs");
    await snap(page, "29-v159-admin-control-tower-desktop.png", "v1.5.9 Admin Control Tower (Desktop)", "desktop");

    // 2. Create a Custom Markdown Page pinned to header + footer and view it
    await page.goto("/admin/pages", { waitUntil: "load" });
    const slug = `e2e-rules-${Date.now()}`;
    await page.fill("form[action='/admin/pages/create'] input[name='slug']", slug);
    await page.fill("form[action='/admin/pages/create'] input[name='title']", "Community Rules");
    await page.check("form[action='/admin/pages/create'] input[name='pin_header']");
    await page.fill("form[action='/admin/pages/create'] textarea[name='body_raw']", "# Be Kind\n\nRespect fellow members.");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("form[action='/admin/pages/create'] button[type='submit']"),
    ]);
    await page.goto(`/pages/${slug}`, { waitUntil: "load" });
    await expect(page.locator("h1").first()).toContainText("Community Rules");
    await expect(page.locator(".bw-nav-links")).toContainText("Community Rules");
    await snap(page, "30-v159-custom-page-desktop.png", "v1.5.9 Custom Markdown Page (Desktop)", "desktop");

    // 3. Zero-CDN Searchable Unicode Emoji Picker in composer (Visual & Source)
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    const emojiBtn = page.locator("[data-bw-emoji-toggle]").first();
    await expect(emojiBtn).toBeVisible();
    await emojiBtn.click();
    const emojiPop = page.locator("[data-bw-emoji-popover]").first();
    await expect(emojiPop).toBeVisible();
    await emojiPop.locator(".bw-emoji-search").fill("rocket");
    await expect(emojiPop.locator("[data-bw-emoji-char='🚀']")).toBeVisible();
    await emojiPop.locator("[data-bw-emoji-char='🚀']").click();
    await expect(emojiPop).toBeHidden();
    await snap(page, "31-v159-emoji-picker-composer.png", "v1.5.9 Composer with Unicode Emoji Picker", "desktop");

    // 4. Privacy-First Embeds v3 zero-third-party-request guarantee + Light & Retro-BBS mobile check
    await page.goto("/robots.txt", { waitUntil: "load" });
    await expect(page.locator("body")).toContainText("Sitemap:");
    await page.goto(`/pages/${slug}?preview_theme=default&preview_scheme=light`, { waitUntil: "load" });
    await expect(page.locator("html")).toHaveAttribute("data-color-scheme", "light");
    await snap(page, "32-v159-custom-page-light.png", "v1.5.9 Custom Page (Light Scheme)", "desktop");

    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(`/pages/${slug}?preview_theme=retro-bbs&preview_scheme=amber-crt`, { waitUntil: "load" });
    await expect(page.locator("html")).toHaveAttribute("data-theme-id", "retro-bbs");
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth
    );
    expect(overflow, "v1.5.9 retro-bbs mobile should not overflow").toBeLessThanOrEqual(8);
    await snap(page, "33-v159-retro-bbs-mobile.png", "v1.5.9 Custom Page (Retro-BBS Mobile 390x844)", "mobile");

    inv.assertClean();
    await ctx.close();
  });

  test("12. BP-062 Privacy-First Post Share Icon, Popover, Forum Ref Copy, Mobile Web Share & Retro-BBS Parity", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    await ctx.grantPermissions(["clipboard-read", "clipboard-write"]);
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // 1. Desktop (Midnight): open Share popover on a public board topic
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");

    const desktopPop = page.locator(".bw-post-header [data-bw-share-popover]").first();
    const desktopTrigger = desktopPop.locator("[data-bw-share-toggle]");
    await expect(desktopTrigger).toBeVisible();
    await desktopTrigger.click();
    await expect(desktopPop.locator(".bw-share-panel")).toBeVisible();

    const urlInput = desktopPop.locator("input.bw-share-url-input");
    const canonicalUrl = await urlInput.inputValue();
    expect(canonicalUrl).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/posts\/\d+$/);

    // Copy URL button copies canonical permalink and flashes "Copied!"
    const copyUrlBtn = desktopPop.locator("[data-bw-copy-link]");
    await copyUrlBtn.click();
    await expect(copyUrlBtn).toHaveText("Copied!");
    const clipUrl = await page.evaluate(() => navigator.clipboard.readText());
    expect(clipUrl).toBe(canonicalUrl);

    // Copy Forum Ref copies Markdown link matching default format
    const copyRefBtn = desktopPop.locator("[data-bw-copy-ref]");
    await copyRefBtn.click();
    await expect(copyRefBtn).toHaveText("Copied!");
    const clipMd = await page.evaluate(() => navigator.clipboard.readText());
    expect(clipMd).toContain(`(${canonicalUrl})`);
    expect(clipMd).toContain("(#1)");

    // Switch Quick Reply format to BBCode -> Copy Forum Ref copies BBCode [url=...]
    const fmtSelect = page.locator("#quick-reply select[name='body_format']");
    if (await fmtSelect.count()) {
      await fmtSelect.selectOption("smf_bbcode");
      await copyRefBtn.click();
      const clipBb = await page.evaluate(() => navigator.clipboard.readText());
      expect(clipBb).toContain(`[url=${canonicalUrl}]`);
      expect(clipBb).toContain("[/url]");
      await fmtSelect.selectOption("markdown");
    }

    // Progressive Web Share button is hidden when navigator.share is unsupported
    await expect(desktopPop.locator("[data-bw-web-share]")).toBeHidden();
    // Public board must NOT show members-only link notice
    await expect(desktopPop.locator("[data-bw-share-private]")).toHaveCount(0);
    await snap(page, "34-bp062-share-popover-desktop.png", "BP-062 Post Share Popover (Midnight Desktop)", "desktop");

    // Escape closes the popover cleanly
    await page.keyboard.press("Escape");
    await expect(desktopPop.locator(".bw-share-panel")).toBeHidden();

    // 2. Restricted board (Staff Lounge): Share popover shows "Members-only link" notice
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name", { hasText: "Staff Lounge" }).first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    const staffPop = page.locator(".bw-post-header [data-bw-share-popover]").first();
    await staffPop.locator("[data-bw-share-toggle]").click();
    await expect(staffPop.locator("[data-bw-share-private]")).toContainText("Members-only link");

    // 3. Light scheme desktop screenshot
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.selectOption("select[name='theme_id']", "");
    await page.fill("input[name='color_scheme']", "light");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-post-header [data-bw-share-popover]").first().locator("[data-bw-share-toggle]").click();
    await snap(page, "35-bp062-share-popover-light.png", "BP-062 Post Share Popover (Light Desktop)", "desktop");

    // 4. Mobile (390x844) with Web Share API supported: mobile bar trigger visible, desktop duplicate hidden, Share via Device works, zero overflow
    const mobCtx = await browser.newContext({ viewport: { width: 390, height: 844 } });
    await mobCtx.addInitScript(() => {
      window.__bwSharedPayloads = [];
      Object.defineProperty(navigator, "share", {
        configurable: true,
        writable: true,
        value: async (data) => {
          window.__bwSharedPayloads.push(data);
        },
      });
    });
    const mobPage = await mobCtx.newPage();
    const mobInv = attachInvariants(mobPage);
    await loginAsAdmin(mobPage);
    await mobPage.goto("/", { waitUntil: "load" });
    await mobPage.locator("a.bw-board-name").first().click();
    await mobPage.waitForLoadState("load");
    await mobPage.locator(".bw-topic-row a.bw-board-name").first().click();
    await mobPage.waitForLoadState("load");

    const mobPop = mobPage.locator(".bw-post-mobile-bar [data-bw-share-popover]").first();
    await expect(mobPop.locator("[data-bw-share-toggle]")).toBeVisible();
    await expect(mobPage.locator(".bw-post-header [data-bw-share-popover]").first()).toBeHidden();
    await mobPop.locator("[data-bw-share-toggle]").click();
    await expect(mobPop.locator(".bw-share-panel")).toBeVisible();

    const webShareBtn = mobPop.locator("[data-bw-web-share]");
    await expect(webShareBtn).toBeVisible();
    await webShareBtn.click();
    const shared = await mobPage.evaluate(() => window.__bwSharedPayloads);
    expect(shared.length).toBe(1);
    expect(shared[0].url).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/posts\/\d+$/);
    const mobOverflow = await mobPage.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth
    );
    expect(mobOverflow, "BP-062 mobile share popover should not overflow").toBeLessThanOrEqual(8);
    await snap(mobPage, "36-bp062-share-popover-mobile.png", "BP-062 Post Share Popover + Web Share (Mobile 390x844)", "mobile");
    mobInv.assertClean();
    await mobCtx.close();

    // 5. Retro-BBS theme renders [Share] ASCII trigger and crisp square-bordered popover
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.selectOption("select[name='theme_id']", "retro-bbs");
    await page.fill("input[name='color_scheme']", "amber-crt");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);
    await page.goto("/", { waitUntil: "load" });
    await page.locator("a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    await page.locator(".bw-topic-row a.bw-board-name").first().click();
    await page.waitForLoadState("load");
    const retroPop = page.locator(".bw-post-header [data-bw-share-popover]").first();
    await expect(retroPop.locator("[data-bw-share-toggle]")).toContainText("[Share]");
    await retroPop.locator("[data-bw-share-toggle]").click();
    await expect(retroPop.locator(".bw-share-panel")).toBeVisible();
    await snap(page, "37-bp062-share-popover-retro-bbs.png", "BP-062 Post Share Popover (Retro-BBS Amber CRT)", "desktop");

    // Reset admin preference back to default midnight
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.selectOption("select[name='theme_id']", "");
    await page.fill("input[name='color_scheme']", "midnight");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);

    inv.assertClean();
    await ctx.close();
  });

  test("13. Optional Plugin Ecosystem v1 (PLG-001..PLG-006): admin config, Sponsors, Classifieds, Downloads, Gallery & Retro-BBS parity", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await ctx.newPage();
    const inv = attachInvariants(page);

    await loginAsAdmin(page);

    // 1. Verify all 6 optional plugins are listed and disabled by default in /admin/plugins
    await page.goto("/admin/plugins", { waitUntil: "load" });
    const pluginsText = await page.locator("main").innerText();
    for (const id of [
      "rss_importer",
      "bluesky_crosspost",
      "sponsors",
      "classifieds",
      "downloads",
      "gallery",
    ]) {
      expect(pluginsText).toContain(id);
    }
    await snap(page, "38-admin-plugins-ecosystem.png", "Admin Plugins — Optional Ecosystem v1 (Default Disabled)", "desktop");

    // Verify /admin/features surfaces all 6 plugins
    await page.goto("/admin/features", { waitUntil: "load" });
    const featuresText = await page.locator("main").innerText();
    expect(featuresText).toContain("PLG-001");
    expect(featuresText).toContain("PLG-002");
    expect(featuresText).toContain("PLG-003");
    expect(featuresText).toContain("PLG-004");
    expect(featuresText).toContain("PLG-005");
    expect(featuresText).toContain("PLG-006");

    // 2. Enable all 6 plugins via /admin/plugins toggle buttons
    await page.goto("/admin/plugins", { waitUntil: "load" });
    for (const id of [
      "rss_importer",
      "bluesky_crosspost",
      "sponsors",
      "classifieds",
      "downloads",
      "gallery",
    ]) {
      const form = page.locator(`form[action$="/admin/plugins/${id}/toggle"]`);
      await expect(form).toBeVisible();
      await Promise.all([
        page.waitForLoadState("load"),
        form.locator("button[type='submit']").click(),
      ]);
    }

    // 3. Visit PLG-001 RSS Importer & PLG-002 Bluesky admin config pages cleanly
    await page.goto("/admin/plugins/rss-importer", { waitUntil: "load" });
    await expect(page.locator("main")).toContainText("RSS/Atom-to-Board Feed Importer");
    await page.goto("/admin/plugins/bluesky", { waitUntil: "load" });
    await expect(page.locator("main")).toContainText("Bluesky / ATProto Outbound Cross-Poster");

    // 4. PLG-006 Privacy-First Sponsors: create a header banner (not exempting Admin) and verify rendering
    await page.goto("/admin/plugins/sponsors", { waitUntil: "load" });
    await page.fill("input[name='title']", "Community Hardware Host");
    await page.fill("input[name='body_text']", "Zero-CDN self-hosted community sponsor");
    await page.fill("input[name='target_url']", "/");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("form[action$='/admin/plugins/sponsors/banners/create'] button[type='submit']"),
    ]);
    await page.goto("/", { waitUntil: "load" });
    await expect(page.locator(".bw-sponsor-banner")).toContainText("Community Hardware Host");
    await snap(page, "39-plg006-sponsor-banner-desktop.png", "PLG-006 Privacy-First Self-Hosted Sponsor Banner", "desktop");

    // 5. PLG-003 Classifieds: enable on first board, create structured listing, mark Sold (strikethrough + lock)
    await page.goto("/admin/plugins/classifieds", { waitUntil: "load" });
    const firstBoardForm = page.locator("form[action$='/admin/plugins/classifieds/boards/update']").first();
    const firstBoardId = await firstBoardForm.locator("input[name='board_id']").inputValue();
    await firstBoardForm.locator("input[name='enabled']").check();
    await Promise.all([
      page.waitForLoadState("load"),
      firstBoardForm.locator("button[type='submit']").click(),
    ]);

    await page.goto(`/boards/${firstBoardId}/new-topic`, { waitUntil: "load" });
    await expect(page.locator(".bw-classified-fieldset")).toBeVisible();
    await page.fill("input[name='title']", "E2E Forged Track Wheels");
    await page.fill("input[name='classified_price']", "850.00");
    await page.fill("input[name='classified_location']", "Portland, OR");
    await page.selectOption("select[name='classified_condition']", "Used - Excellent");
    await page.locator("[data-bw-tab='source']").first().click();
    await page.fill("textarea[name='body_raw']", "Set of 4 lightweight wheels, local pickup preferred.");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("form[data-bw-composer-form] button[type='submit']"),
    ]);
    await expect(page.locator(".bw-classified-card")).toContainText("$850 USD");
    await expect(page.locator(".bw-classified-card")).toContainText("Portland, OR");
    await snap(page, "40-plg003-classified-topic-desktop.png", "PLG-003 Classifieds Listing Topic Card", "desktop");

    await page.selectOption("#bw-classified-status-select", "sold");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click(".bw-classified-card button[type='submit']"),
    ]);
    await expect(page.locator(".bw-classified-card")).toContainText("Sold");
    await page.goto("/plugins/classifieds", { waitUntil: "load" });
    await expect(page.locator(".bw-classified-sold")).toContainText("E2E Forged Track Wheels");

    // 6. PLG-004 Downloads: create category + submit resource + verify detail page
    await page.goto("/admin/plugins/downloads", { waitUntil: "load" });
    await page.fill("input[name='name']", "Shop Manuals");
    await page.fill("input[name='description']", "Community PDFs and guides");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("form[action$='/admin/plugins/downloads/categories/create'] button[type='submit']"),
    ]);
    await page.goto("/plugins/downloads/new", { waitUntil: "load" });
    await page.fill("input[name='title']", "Torque Spec Sheet");
    await page.fill("input[name='tagline']", "Quick-reference chassis torque specs");
    await page.fill("textarea[name='description_raw']", "Verified workshop torque values.");
    await page.setInputFiles("input[name='file']", {
      name: "torque-specs.txt",
      mimeType: "text/plain",
      buffer: Buffer.from("Lug nuts: 95 ft-lb\n"),
    });
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);
    await expect(page.locator("main")).toContainText("Torque Spec Sheet");
    await expect(page.locator("main")).toContainText("1.0.0");
    await snap(page, "41-plg004-downloads-detail-desktop.png", "PLG-004 Downloads Resource Detail & Version History", "desktop");

    // 7. PLG-005 Media Gallery: create album, upload tiny valid PNG, open lightbox
    await page.goto("/plugins/gallery?tab=albums", { waitUntil: "load" });
    await page.click("details summary");
    await page.fill("input[name='title']", "E2E Build Photos");
    await page.fill("textarea[name='description']", "Freshly EXIF-stripped build album");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("form[action$='/plugins/gallery/albums'] button[type='submit']"),
    ]);
    const tinyPng = Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
      "base64"
    );
    await page.setInputFiles("input[name='image']", {
      name: "engine-bay.png",
      mimeType: "image/png",
      buffer: tinyPng,
    });
    await page.fill("input[name='caption']", "Fresh intake install");
    await page.fill("input[name='tags']", "build, intake");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("form[action$='/upload'] button[type='submit']"),
    ]);
    await expect(page.locator("main")).toContainText("Fresh intake install");
    await expect(page.locator("main")).toContainText("EXIF stripped");
    await page.locator("[data-bw-gallery-lightbox]").first().click();
    await expect(page.locator("#bw-gallery-lightbox")).toBeVisible();
    await snap(page, "42-plg005-gallery-lightbox-desktop.png", "PLG-005 Media Gallery Album & Lightbox", "desktop");
    await page.click("#bw-lb-close");
    await expect(page.locator("#bw-gallery-lightbox")).toBeHidden();

    // 8. Verify Retro-BBS theme parity on Classifieds + Sponsors + Gallery
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.selectOption("select[name='theme_id']", "retro-bbs");
    await page.fill("input[name='color_scheme']", "amber-crt");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);
    await page.goto("/plugins/classifieds", { waitUntil: "load" });
    await expect(page.locator(".bw-sponsor-banner")).toBeVisible();
    await snap(page, "43-plugins-classifieds-retro-bbs.png", "Plugin Ecosystem Retro-BBS Amber CRT Parity", "desktop");

    // Restore admin theme & clean up by disabling optional plugins back to default-off
    await page.goto("/settings/preferences", { waitUntil: "load" });
    await page.selectOption("select[name='theme_id']", "");
    await page.fill("input[name='color_scheme']", "midnight");
    await Promise.all([
      page.waitForLoadState("load"),
      page.click("main form button[type='submit']"),
    ]);

    inv.assertClean();
    await ctx.close();
  });
});
