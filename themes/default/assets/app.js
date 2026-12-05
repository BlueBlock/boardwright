(function () {
  "use strict";

  const THEME_SCHEMES = {
    default: [
      { id: "auto", label: "Auto (System)" },
      { id: "light", label: "Light" },
      { id: "dark", label: "Dark" }
    ],
    "retro-bbs": [
      { id: "amber-crt", label: "Amber CRT" },
      { id: "green-phosphor", label: "Green Phosphor" },
      { id: "ansi-16", label: "DOS ANSI-16" },
      { id: "paper-terminal", label: "Paper Terminal" }
    ]
  };

  function resolveScheme(themeId, schemeId) {
    if (themeId === "default" && schemeId === "auto") {
      return window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches
        ? "dark"
        : "light";
    }
    return schemeId;
  }

  function applyTheme(themeId, schemeChoice) {
    const html = document.documentElement;
    const validSchemes = THEME_SCHEMES[themeId] || THEME_SCHEMES.default;
    const chosen = validSchemes.some((s) => s.id === schemeChoice)
      ? schemeChoice
      : validSchemes[0].id;

    html.setAttribute("data-theme-id", themeId);
    html.setAttribute("data-color-scheme", resolveScheme(themeId, chosen));
    try {
      localStorage.setItem("bw_theme_id", themeId);
      localStorage.setItem("bw_color_scheme", chosen);
    } catch (_) {}

    const themeSelect = document.querySelector("[data-bw-theme-select]");
    const schemeSelect = document.querySelector("[data-bw-scheme-select]");
    if (themeSelect) themeSelect.value = themeId;
    if (schemeSelect) {
      schemeSelect.innerHTML = "";
      validSchemes.forEach((s) => {
        const opt = document.createElement("option");
        opt.value = s.id;
        opt.textContent = s.label;
        if (s.id === chosen) opt.selected = true;
        schemeSelect.appendChild(opt);
      });
    }
  }

  function initThemePicker() {
    const picker = document.querySelector("[data-bw-theme-picker]");
    if (!picker) return;

    let savedTheme = "default";
    let savedScheme = "auto";
    try {
      savedTheme = localStorage.getItem("bw_theme_id") || "default";
      savedScheme = localStorage.getItem("bw_color_scheme") || "auto";
    } catch (_) {}

    if (!THEME_SCHEMES[savedTheme]) savedTheme = "default";
    applyTheme(savedTheme, savedScheme);

    const themeSelect = picker.querySelector("[data-bw-theme-select]");
    const schemeSelect = picker.querySelector("[data-bw-scheme-select]");
    if (themeSelect) {
      themeSelect.addEventListener("change", () => {
        const nextTheme = themeSelect.value;
        const firstScheme = (THEME_SCHEMES[nextTheme] || THEME_SCHEMES.default)[0].id;
        applyTheme(nextTheme, firstScheme);
      });
    }
    if (schemeSelect) {
      schemeSelect.addEventListener("change", () => {
        applyTheme(themeSelect ? themeSelect.value : "default", schemeSelect.value);
      });
    }
  }

  function initCategoryCollapse() {
    document.querySelectorAll("[data-bw-collapse-toggle]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const panel = btn.closest(".bw-panel");
        if (!panel) return;
        const collapsed = panel.classList.toggle("is-collapsed");
        btn.setAttribute("aria-expanded", String(!collapsed));
        btn.textContent = collapsed ? "[+]" : "[-]";
      });
    });
  }

  function initIgnoreReveals() {
    document.querySelectorAll("[data-bw-ignore-toggle]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const post = btn.closest(".bw-post");
        if (!post) return;
        const isCollapsed = post.classList.contains("is-ignored-collapsed");
        post.classList.toggle("is-ignored-collapsed", !isCollapsed);
        post.classList.toggle("is-ignored-revealed", isCollapsed);
        btn.textContent = isCollapsed ? "Hide Post" : "Reveal Post";
      });
    });
  }

  function initCopyButtons() {
    document.querySelectorAll("[data-bw-copy-code]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const block = btn.closest(".bw-code-block");
        const code = block ? block.querySelector("code") : null;
        if (!code) return;
        try {
          await navigator.clipboard.writeText(code.textContent || "");
          const orig = btn.textContent;
          btn.textContent = "Copied!";
          setTimeout(() => { btn.textContent = orig; }, 1400);
        } catch (_) {}
      });
    });
  }

  function initMultiQuoteAndComposer() {
    const quotedIds = new Set();
    const trayBadge = document.querySelector("[data-bw-multiquote-count]");
    const textarea = document.querySelector("[data-bw-composer-input]");
    const formatSelect = document.querySelector("[data-bw-format-select]");

    function updateTray() {
      if (trayBadge) {
        trayBadge.textContent = String(quotedIds.size);
        trayBadge.hidden = quotedIds.size === 0;
      }
    }

    document.querySelectorAll("[data-bw-multiquote]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.getAttribute("data-post-id");
        if (!id) return;
        if (quotedIds.has(id)) {
          quotedIds.delete(id);
          btn.textContent = "+ Multi-Quote";
        } else {
          quotedIds.add(id);
          btn.textContent = "Quoted ✓";
        }
        updateTray();
      });
    });

    document.querySelectorAll("[data-bw-quote]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (!textarea) return;
        const author = btn.getAttribute("data-quote-author") || "Member";
        const postId = btn.getAttribute("data-post-id") || "1";
        const mode = formatSelect ? formatSelect.value : "markdown";
        const snippet = mode === "smf_bbcode"
          ? `[quote author=${author} link=msg=${postId}]\nQuoted text...\n[/quote]\n\n`
          : `[quote author="${author}" link="/posts/${postId}"]\nQuoted text...\n[/quote]\n\n`;
        textarea.value += snippet;
        textarea.focus();
      });
    });

    const insertTrayBtn = document.querySelector("[data-bw-insert-quotes]");
    if (insertTrayBtn && textarea) {
      insertTrayBtn.addEventListener("click", () => {
        if (quotedIds.size === 0) return;
        const mode = formatSelect ? formatSelect.value : "markdown";
        quotedIds.forEach((id) => {
          textarea.value += mode === "smf_bbcode"
            ? `[quote link=msg=${id}]Quoted post #${id}...[/quote]\n\n`
            : `[quote link="/posts/${id}"]Quoted post #${id}...[/quote]\n\n`;
        });
        quotedIds.clear();
        document.querySelectorAll("[data-bw-multiquote]").forEach((b) => {
          b.textContent = "+ Multi-Quote";
        });
        updateTray();
        textarea.focus();
      });
    }
  }

  function initLightbox() {
    const modal = document.getElementById("bw-lightbox");
    if (!modal) return;
    const triggers = Array.from(document.querySelectorAll("[data-bw-lightbox]"));
    if (triggers.length === 0) return;

    const img = modal.querySelector(".bw-lightbox-img");
    const caption = modal.querySelector("[data-bw-lightbox-caption]");
    const closeBtn = modal.querySelector("[data-bw-lightbox-close]");
    const prevBtn = modal.querySelector("[data-bw-lightbox-prev]");
    const nextBtn = modal.querySelector("[data-bw-lightbox-next]");
    let idx = 0;

    function show(newIdx) {
      idx = (newIdx + triggers.length) % triggers.length;
      const el = triggers[idx];
      img.src = el.getAttribute("data-full-src") || "";
      img.alt = el.getAttribute("data-caption") || "Attachment preview";
      caption.textContent = `${el.getAttribute("data-caption") || ""} (${idx + 1} / ${triggers.length})`;
      modal.classList.add("is-open");
      modal.setAttribute("aria-hidden", "false");
    }

    function hide() {
      modal.classList.remove("is-open");
      modal.setAttribute("aria-hidden", "true");
    }

    triggers.forEach((el, i) => {
      el.addEventListener("click", () => show(i));
    });
    if (closeBtn) closeBtn.addEventListener("click", hide);
    if (prevBtn) prevBtn.addEventListener("click", () => show(idx - 1));
    if (nextBtn) nextBtn.addEventListener("click", () => show(idx + 1));
    modal.addEventListener("click", (e) => {
      if (e.target === modal) hide();
    });
    document.addEventListener("keydown", (e) => {
      if (!modal.classList.contains("is-open")) return;
      if (e.key === "Escape") hide();
      else if (e.key === "ArrowLeft") show(idx - 1);
      else if (e.key === "ArrowRight") show(idx + 1);
    });
  }

  document.addEventListener("DOMContentLoaded", () => {
    initThemePicker();
    initCategoryCollapse();
    initIgnoreReveals();
    initCopyButtons();
    initMultiQuoteAndComposer();
    initLightbox();
  });
})();
