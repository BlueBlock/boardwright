(function () {
  "use strict";

  const THEME_SCHEMES = {
    default: [
      { id: "midnight", label: "Midnight Cobalt" },
      { id: "auto", label: "Auto (System)" },
      { id: "light", label: "Light" },
      { id: "dark", label: "Dark" },
      { id: "graphite", label: "Graphite" }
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
        ? "midnight"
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
    const STORAGE_KEY = "bw:collapsed-cats";
    let saved = {};
    try {
      saved = JSON.parse(localStorage.getItem(STORAGE_KEY) || "{}") || {};
    } catch (_) {
      saved = {};
    }

    document.querySelectorAll("[data-bw-collapse-toggle]").forEach((btn) => {
      const panel = btn.closest(".bw-panel");
      if (!panel) return;
      const catId = btn.getAttribute("data-category-id") || panel.getAttribute("data-bw-category-id");
      if (catId && Object.prototype.hasOwnProperty.call(saved, catId)) {
        const shouldCollapse = Boolean(saved[catId]);
        panel.classList.toggle("is-collapsed", shouldCollapse);
        btn.setAttribute("aria-expanded", String(!shouldCollapse));
        btn.textContent = shouldCollapse ? "[+]" : "[-]";
      }
      btn.addEventListener("click", () => {
        const collapsed = panel.classList.toggle("is-collapsed");
        btn.setAttribute("aria-expanded", String(!collapsed));
        btn.textContent = collapsed ? "[+]" : "[-]";
        if (catId) {
          saved[catId] = collapsed;
          try {
            localStorage.setItem(STORAGE_KEY, JSON.stringify(saved));
          } catch (_) {}
        }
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
    const openLink = modal.querySelector("[data-bw-lightbox-open]");
    const closeBtn = modal.querySelector("[data-bw-lightbox-close]");
    const prevBtn = modal.querySelector("[data-bw-lightbox-prev]");
    const nextBtn = modal.querySelector("[data-bw-lightbox-next]");
    let idx = 0;

    function show(newIdx) {
      idx = (newIdx + triggers.length) % triggers.length;
      const el = triggers[idx];
      const src = el.getAttribute("data-full-src") || "";
      img.src = src;
      img.alt = el.getAttribute("data-caption") || "Attachment preview";
      caption.textContent = `${el.getAttribute("data-caption") || ""} (${idx + 1} / ${triggers.length})`;
      if (openLink) openLink.href = src || "#";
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

  function b64urlToBuf(str) {
    const pad = "=".repeat((4 - (str.length % 4)) % 4);
    const bin = atob(str.replace(/-/g, "+").replace(/_/g, "/") + pad);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out.buffer;
  }

  function bufToB64url(buf) {
    const bytes = new Uint8Array(buf);
    let bin = "";
    for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function initHighlightAndMultiQuote() {
    const STORAGE_KEY = "bw_multiquote_v1";
    const insertBtn = document.querySelector("[data-bw-insert-quotes]");
    const countEl = document.querySelector("[data-bw-quote-count]");
    const replyArea = document.querySelector("#quick-reply textarea[name='body_raw'], textarea[name='body_raw']");

    function loadQueue() {
      try { return JSON.parse(localStorage.getItem(STORAGE_KEY) || "[]"); } catch (_) { return []; }
    }
    function saveQueue(items) {
      try { localStorage.setItem(STORAGE_KEY, JSON.stringify(items)); } catch (_) {}
      if (insertBtn && countEl) {
        countEl.textContent = String(items.length);
        insertBtn.hidden = items.length === 0;
      }
    }
    function appendQuote(author, postId, snippet) {
      if (!replyArea) return;
      const lines = snippet.trim().split(/\r?\n/).map((l) => `> ${l}`).join("\n");
      const block = `> **${author}** ([#${postId}](/posts/${postId})):\n${lines}\n\n`;
      const parentForm = replyArea.closest("[data-bw-composer-form]");
      if (parentForm && parentForm._bwComposer && parentForm._bwComposer.isVisual()) {
        parentForm._bwComposer.appendMarkdown(block);
        parentForm._bwComposer.focus();
      } else {
        replyArea.value = (replyArea.value ? replyArea.value.trimEnd() + "\n\n" : "") + block;
        replyArea.dispatchEvent(new Event("input", { bubbles: true }));
        replyArea.focus();
      }
    }

    saveQueue(loadQueue());

    document.querySelectorAll("[data-bw-multiquote]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const postId = btn.getAttribute("data-post-id") || "";
        const author = btn.getAttribute("data-author") || "Member";
        const article = btn.closest("article");
        const bodyEl = article ? article.querySelector(".bw-post-body") : null;
        const text = (bodyEl ? bodyEl.innerText : "").trim().slice(0, 600);
        const q = loadQueue();
        if (!q.some((x) => x.postId === postId)) {
          q.push({ postId, author, text });
          saveQueue(q);
          btn.textContent = "Queued ✓";
        }
      });
    });

    if (insertBtn && replyArea) {
      insertBtn.addEventListener("click", () => {
        const q = loadQueue();
        q.forEach((item) => appendQuote(item.author, item.postId, item.text));
        saveQueue([]);
      });
    }

    // Highlight-to-Quote popover on post body selections
    if (replyArea) {
      const pop = document.createElement("button");
      pop.type = "button";
      pop.className = "bw-btn bw-btn--sm bw-btn--primary bw-quote-popover";
      pop.textContent = "Quote selection";
      pop.hidden = true;
      document.body.appendChild(pop);

      let pendingSel = null;
      document.addEventListener("mouseup", () => {
        const sel = window.getSelection();
        if (!sel || sel.isCollapsed) { pop.hidden = true; return; }
        const text = sel.toString().trim();
        if (text.length < 3) { pop.hidden = true; return; }
        const anchor = sel.anchorNode && sel.anchorNode.nodeType === 3 ? sel.anchorNode.parentElement : sel.anchorNode;
        const body = anchor && anchor.closest ? anchor.closest(".bw-post-body") : null;
        if (!body) { pop.hidden = true; return; }
        const article = body.closest("article");
        const postId = article ? (article.id || "").replace("post-", "") : "";
        const authorBtn = article ? article.querySelector("[data-bw-multiquote]") : null;
        const author = authorBtn ? authorBtn.getAttribute("data-author") || "Member" : "Member";
        const rect = sel.getRangeAt(0).getBoundingClientRect();
        pendingSel = { author, postId, text: text.slice(0, 800) };
        pop.style.left = `${Math.max(8, rect.left + window.scrollX)}px`;
        pop.style.top = `${Math.max(8, rect.top + window.scrollY - 34)}px`;
        pop.hidden = false;
      });

      pop.addEventListener("click", () => {
        if (pendingSel) {
          appendQuote(pendingSel.author, pendingSel.postId, pendingSel.text);
          pendingSel = null;
        }
        pop.hidden = true;
      });
    }
  }

  function getActiveComposerFormat(form) {
    if (!form) return "markdown";
    const locked = form.getAttribute("data-locked-format");
    if (locked) return locked;
    const fmtSel = form.querySelector("select[name='body_format']");
    if (fmtSel && fmtSel.value) return fmtSel.value;
    return form.getAttribute("data-default-format") || "markdown";
  }

  function insertTextAtCursor(textarea, snippet, selectStartOffset, selectEndOffset) {
    const start = textarea.selectionStart || 0;
    const end = textarea.selectionEnd || 0;
    const before = textarea.value.slice(0, start);
    const after = textarea.value.slice(end);
    textarea.value = before + snippet + after;
    const nextStart = typeof selectStartOffset === "number" ? start + selectStartOffset : start + snippet.length;
    const nextEnd = typeof selectEndOffset === "number" ? start + selectEndOffset : nextStart;
    textarea.focus();
    textarea.setSelectionRange(nextStart, nextEnd);
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
  }

  function formatAttachmentInsertion(form, att) {
    const fmt = getActiveComposerFormat(form);
    if (fmt === "smf_bbcode") {
      return `\n[attach=${att.id}]\n`;
    }
    const url = att.url || `/attachments/${att.id}`;
    const safeName = (att.filename || "attachment").replace(/[\[\]]/g, "");
    return att.is_image ? `\n![${safeName}](${url})\n` : `\n[${safeName}](${url})\n`;
  }

  function initAutoSaveAndPasteUpload() {
    document.querySelectorAll("[data-bw-composer-form]").forEach((form) => {
      const textarea = form.querySelector("textarea[name='body_raw']");
      const csrfInput = form.querySelector("input[name='_csrf']");
      const draftUrl = form.getAttribute("data-draft-url");
      const uploadUrl = form.getAttribute("data-upload-url");
      const deleteBase = form.getAttribute("data-delete-attach-base") || "/composer/attachments";
      const topicId = form.getAttribute("data-topic-id") || "";
      const boardId = form.getAttribute("data-board-id") || "";
      const draftStatus = form.querySelector("[data-bw-draft-status]") || document.querySelector("[data-bw-draft-status]");
      const uploadStatus = form.querySelector("[data-bw-upload-status]");
      const attachIdsInput = form.querySelector("[data-bw-attachment-ids]");
      const removeIdsInput = form.querySelector("[data-bw-remove-attachment-ids]");
      const attachTray = form.querySelector("[data-bw-attach-tray]");
      const dropzone = form.querySelector("[data-bw-dropzone]") || textarea;
      const fileInput = form.querySelector("[data-bw-file-input]");
      if (!textarea || !csrfInput) return;

      let timer = null;
      if (draftUrl && !form.getAttribute("data-edit-post-id")) {
        textarea.addEventListener("input", () => {
          clearTimeout(timer);
          timer = setTimeout(async () => {
            const params = new URLSearchParams();
            params.set("_csrf", csrfInput.value);
            if (topicId) params.set("topic_id", topicId);
            if (boardId) params.set("board_id", boardId);
            params.set("body_raw", textarea.value);
            params.set("body_format", getActiveComposerFormat(form));
            try {
              const resp = await fetch(draftUrl, { method: "POST", body: params });
              if (resp.ok && draftStatus) draftStatus.textContent = "Draft saved";
            } catch (_) {}
          }, 2500);
        });
      }

      function addDraftId(id) {
        if (!attachIdsInput) return;
        const cur = attachIdsInput.value ? attachIdsInput.value.split(",").filter(Boolean) : [];
        const sid = String(id);
        if (!cur.includes(sid)) {
          cur.push(sid);
          attachIdsInput.value = cur.join(",");
        }
      }

      function removeDraftId(id) {
        if (!attachIdsInput) return;
        const sid = String(id);
        const next = attachIdsInput.value.split(",").filter((v) => v && v !== sid);
        attachIdsInput.value = next.join(",");
      }

      function renderDraftChip(att) {
        if (!attachTray) return;
        attachTray.hidden = false;
        const chip = document.createElement("div");
        chip.className = "bw-attach-chip";
        chip.setAttribute("data-bw-draft-attach", String(att.id));
        if (att.is_image && att.url) {
          const img = document.createElement("img");
          img.className = "bw-attach-chip-thumb";
          img.src = att.url;
          img.alt = att.filename || "attachment";
          img.loading = "lazy";
          chip.appendChild(img);
        }
        const info = document.createElement("div");
        info.className = "bw-attach-chip-info";
        const nameEl = document.createElement("span");
        nameEl.className = "bw-attach-chip-name";
        nameEl.textContent = att.filename || `Attachment #${att.id}`;
        const sizeEl = document.createElement("span");
        sizeEl.className = "bw-text-muted";
        sizeEl.textContent = att.size_label || "";
        info.appendChild(nameEl);
        info.appendChild(sizeEl);
        chip.appendChild(info);

        const actions = document.createElement("div");
        actions.className = "bw-attach-chip-actions";
        const insertBtn = document.createElement("button");
        insertBtn.type = "button";
        insertBtn.className = "bw-btn bw-btn--sm";
        insertBtn.textContent = "Insert";
        insertBtn.addEventListener("click", () => {
          if (form._bwComposer && form._bwComposer.isVisual()) {
            if (att.is_image) {
              form._bwComposer.insertImage(att.url, att.filename);
            } else {
              form._bwComposer.insertLink(att.url, att.filename);
            }
          } else {
            insertTextAtCursor(textarea, formatAttachmentInsertion(form, att));
          }
        });
        const removeBtn = document.createElement("button");
        removeBtn.type = "button";
        removeBtn.className = "bw-btn bw-btn--sm";
        removeBtn.textContent = "Remove";
        removeBtn.addEventListener("click", async () => {
          try {
            await fetch(`${deleteBase}/${att.id}`, {
              method: "DELETE",
              headers: { "x-csrf-token": csrfInput.value }
            });
          } catch (_) {}
          removeDraftId(att.id);
          chip.remove();
          if (attachTray.children.length === 0) attachTray.hidden = true;
        });
        actions.appendChild(insertBtn);
        actions.appendChild(removeBtn);
        chip.appendChild(actions);
        attachTray.appendChild(chip);
      }

      // Wire existing attachment chips on Edit Post
      if (attachTray) {
        attachTray.querySelectorAll("[data-bw-existing-attach]").forEach((chip) => {
          const id = Number(chip.getAttribute("data-bw-existing-attach"));
          const att = {
            id,
            filename: chip.getAttribute("data-filename") || "attachment",
            is_image: chip.getAttribute("data-is-image") === "1",
            url: chip.getAttribute("data-url") || `/attachments/${id}`
          };
          const insBtn = chip.querySelector("[data-bw-insert-attach]");
          if (insBtn) {
            insBtn.addEventListener("click", () => {
              if (form._bwComposer && form._bwComposer.isVisual()) {
                if (att.is_image) {
                  form._bwComposer.insertImage(att.url, att.filename);
                } else {
                  form._bwComposer.insertLink(att.url, att.filename);
                }
              } else {
                insertTextAtCursor(textarea, formatAttachmentInsertion(form, att));
              }
            });
          }
          const remBtn = chip.querySelector("[data-bw-toggle-remove-attach]");
          if (remBtn && removeIdsInput) {
            remBtn.addEventListener("click", () => {
              const sid = String(id);
              const cur = removeIdsInput.value ? removeIdsInput.value.split(",").filter(Boolean) : [];
              const idx = cur.indexOf(sid);
              if (idx >= 0) {
                cur.splice(idx, 1);
                chip.classList.remove("is-marked-remove");
                remBtn.textContent = "Remove";
              } else {
                cur.push(sid);
                chip.classList.add("is-marked-remove");
                remBtn.textContent = "Undo";
              }
              removeIdsInput.value = cur.join(",");
            });
          }
        });
      }

      async function uploadFile(file) {
        if (!uploadUrl || !file) return;
        if (uploadStatus) uploadStatus.textContent = `Uploading ${file.name || "image"}...`;
        const fd = new FormData();
        fd.append("file", file, file.name || "pasted-image.png");
        try {
          const resp = await fetch(uploadUrl, {
            method: "POST",
            headers: { "x-csrf-token": csrfInput.value },
            body: fd
          });
          if (!resp.ok) {
            const msg = resp.status === 413 ? "File too large" : "Upload failed";
            if (uploadStatus) uploadStatus.textContent = msg;
            return;
          }
          const data = await resp.json();
          const att = {
            id: data.id,
            filename: data.filename,
            mime_type: data.mime_type,
            size_label: data.size_label || "",
            url: data.url || `/attachments/${data.id}`,
            is_image: Boolean(data.is_image || (data.mime_type && data.mime_type.startsWith("image/")))
          };
          addDraftId(att.id);
          renderDraftChip(att);
          if (form._bwComposer && form._bwComposer.isVisual()) {
            if (att.is_image) {
              form._bwComposer.insertImage(att.url, att.filename);
            } else {
              form._bwComposer.insertLink(att.url, att.filename);
            }
          } else {
            insertTextAtCursor(textarea, formatAttachmentInsertion(form, att));
          }
          if (uploadStatus) uploadStatus.textContent = `Uploaded ${att.filename} (EXIF stripped)`;
        } catch (_) {
          if (uploadStatus) uploadStatus.textContent = "Upload error";
        }
      }

      form._bwUploadFiles = (files) => {
        if (!files || !files.length) return;
        Array.from(files).forEach(uploadFile);
      };

      if (fileInput) {
        fileInput.addEventListener("change", () => {
          const files = fileInput.files;
          if (files && files.length) {
            Array.from(files).forEach(uploadFile);
            fileInput.value = "";
          }
        });
      }

      textarea.addEventListener("paste", (e) => {
        const items = e.clipboardData && e.clipboardData.items;
        if (!items) return;
        for (const it of items) {
          if (it.kind === "file" && it.type.startsWith("image/")) {
            e.preventDefault();
            uploadFile(it.getAsFile());
            break;
          }
        }
      });

      let dragDepth = 0;
      function hasFiles(e) {
        return e.dataTransfer && Array.from(e.dataTransfer.types || []).includes("Files");
      }
      if (dropzone) {
        dropzone.addEventListener("dragenter", (e) => {
          if (!hasFiles(e)) return;
          e.preventDefault();
          dragDepth += 1;
          dropzone.classList.add("is-dragover");
        });
        dropzone.addEventListener("dragover", (e) => {
          if (!hasFiles(e)) return;
          e.preventDefault();
        });
        dropzone.addEventListener("dragleave", (e) => {
          if (!hasFiles(e)) return;
          dragDepth = Math.max(0, dragDepth - 1);
          if (dragDepth === 0) dropzone.classList.remove("is-dragover");
        });
        dropzone.addEventListener("drop", (e) => {
          dragDepth = 0;
          dropzone.classList.remove("is-dragover");
          const files = e.dataTransfer && e.dataTransfer.files;
          if (!files || !files.length) return;
          e.preventDefault();
          Array.from(files).forEach(uploadFile);
        });
      }
    });
  }

  function initComposerToolbarAndPreview() {
    const preferredMode = (document.body.getAttribute("data-bw-composer-mode") || "visual").toLowerCase();

    document.querySelectorAll("[data-bw-composer-toolbar]").forEach((toolbar) => {
      const form = toolbar.closest("[data-bw-composer-form]");
      const sel = toolbar.getAttribute("data-target-textarea");
      const textarea = (sel && document.querySelector(sel)) || (form && form.querySelector("textarea[name='body_raw']"));
      const visualPane = form && form.querySelector("[data-bw-visual-pane]");
      const previewPane = form && form.querySelector("[data-bw-preview-pane]");
      const csrfInput = form && form.querySelector("input[name='_csrf']");
      const fmtSel = form && form.querySelector("select[name='body_format']");
      if (!form || !textarea) return;

      const visualTab = toolbar.querySelector("[data-bw-tab='visual']");
      const sourceTab = toolbar.querySelector("[data-bw-tab='source']") || toolbar.querySelector("[data-bw-tab='write']");
      const previewTab = toolbar.querySelector("[data-bw-tab='preview']");
      const fmtButtons = Array.from(toolbar.querySelectorAll("[data-bw-fmt]"));

      let activeMode = "source";
      let visualCtrl = null;
      const wasRequired = textarea.hasAttribute("required");

      function isMarkdownFormat() {
        return getActiveComposerFormat(form) !== "smf_bbcode";
      }

      function canUseVisual() {
        return Boolean(
          visualPane &&
          window.BoardwrightVisualEditor &&
          typeof window.BoardwrightVisualEditor.create === "function" &&
          isMarkdownFormat()
        );
      }

      function syncActiveButtonStates(state) {
        fmtButtons.forEach((btn) => {
          const kind = btn.getAttribute("data-bw-fmt");
          btn.classList.toggle("is-active", Boolean(state && kind && state[kind]));
        });
      }

      function ensureVisualController() {
        if (visualCtrl || !visualPane || !window.BoardwrightVisualEditor) return visualCtrl;
        visualCtrl = window.BoardwrightVisualEditor.create({
          mountEl: visualPane,
          placeholder: textarea.getAttribute("placeholder") || "Write your message...",
          initialMarkdown: textarea.value || "",
          onUpdate(md) {
            textarea.value = md;
            textarea.dispatchEvent(new Event("input", { bubbles: true }));
          },
          onSelectionChange(state) {
            if (activeMode === "visual") syncActiveButtonStates(state);
          },
          onPasteFiles(files) {
            if (form._bwUploadFiles) form._bwUploadFiles(files);
          },
          onDropFiles(files) {
            if (form._bwUploadFiles) form._bwUploadFiles(files);
          }
        });
        return visualCtrl;
      }

      function setTabHighlight(mode) {
        const map = [
          [visualTab, mode === "visual"],
          [sourceTab, mode === "source"],
          [previewTab, mode === "preview"]
        ];
        map.forEach(([tab, isOn]) => {
          if (!tab) return;
          tab.classList.toggle("bw-btn--primary", isOn);
          tab.setAttribute("aria-selected", isOn ? "true" : "false");
        });
      }

      function updateVisualTabAvailability() {
        if (!visualTab) return;
        const ok = canUseVisual();
        visualTab.disabled = !ok;
        visualTab.title = ok
          ? "Live visual editor (Markdown)"
          : "Visual mode is available for Markdown; BBCode stays in lossless Source + Preview mode";
        if (!ok && activeMode === "visual") {
          setMode("source", false);
        }
      }

      async function setMode(nextMode, shouldFocus) {
        if (nextMode === "visual" && !canUseVisual()) {
          nextMode = "source";
        }
        if (activeMode === "visual" && visualCtrl && nextMode !== "visual") {
          textarea.value = visualCtrl.getMarkdown();
        }
        activeMode = nextMode;
        setTabHighlight(nextMode);

        if (nextMode === "visual") {
          const ctrl = ensureVisualController();
          if (!ctrl) {
            setMode("source", shouldFocus);
            return;
          }
          ctrl.setMarkdown(textarea.value || "");
          textarea.hidden = true;
          if (wasRequired) textarea.removeAttribute("required");
          if (previewPane) previewPane.hidden = true;
          visualPane.hidden = false;
          syncActiveButtonStates(ctrl.getActiveState());
          if (shouldFocus) ctrl.focus();
        } else if (nextMode === "source") {
          if (visualPane) visualPane.hidden = true;
          if (previewPane) previewPane.hidden = true;
          textarea.hidden = false;
          if (wasRequired) textarea.setAttribute("required", "");
          syncActiveButtonStates(null);
          if (shouldFocus) textarea.focus();
        } else if (nextMode === "preview") {
          if (visualPane) visualPane.hidden = true;
          textarea.hidden = true;
          if (wasRequired) textarea.removeAttribute("required");
          syncActiveButtonStates(null);
          if (!previewPane || !previewTab || !csrfInput) return;
          const previewUrl = previewTab.getAttribute("data-preview-url");
          if (!previewUrl) return;
          previewPane.hidden = false;
          previewPane.textContent = "Rendering preview...";

          const params = new URLSearchParams();
          params.set("_csrf", csrfInput.value);
          params.set("body_raw", textarea.value);
          params.set("body_format", getActiveComposerFormat(form));
          const attInput = form.querySelector("[data-bw-attachment-ids]");
          if (attInput && attInput.value) params.set("attachment_ids", attInput.value);
          const editPostId = form.getAttribute("data-edit-post-id");
          if (editPostId) params.set("post_id", editPostId);

          try {
            const resp = await fetch(previewUrl, { method: "POST", body: params });
            if (!resp.ok) {
              previewPane.textContent = "Preview failed.";
              return;
            }
            const html = await resp.text();
            previewPane.innerHTML = html || "<p class=\"bw-text-muted\">Nothing to preview.</p>";
          } catch (_) {
            previewPane.textContent = "Preview unavailable.";
          }
        }
      }

      form._bwComposer = {
        isVisual: () => activeMode === "visual" && Boolean(visualCtrl),
        setMode: (m) => setMode(m, true),
        syncToTextarea() {
          if (activeMode === "visual" && visualCtrl) {
            textarea.value = visualCtrl.getMarkdown();
          }
        },
        insertImage(url, alt) {
          if (activeMode === "visual" && visualCtrl) {
            visualCtrl.insertImage(url, alt);
            textarea.value = visualCtrl.getMarkdown();
          }
        },
        insertLink(url, text) {
          if (activeMode === "visual" && visualCtrl) {
            visualCtrl.insertLink(url, text);
            textarea.value = visualCtrl.getMarkdown();
          }
        },
        insertText(text) {
          if (activeMode === "visual" && visualCtrl) {
            visualCtrl.insertText(text);
            textarea.value = visualCtrl.getMarkdown();
          }
        },
        appendMarkdown(md) {
          if (activeMode === "visual" && visualCtrl) {
            visualCtrl.appendMarkdown(md);
            textarea.value = visualCtrl.getMarkdown();
          }
        },
        focus() {
          if (activeMode === "visual" && visualCtrl) {
            visualCtrl.focus();
          } else {
            textarea.focus();
          }
        }
      };

      form.addEventListener("submit", (e) => {
        if (activeMode === "visual" && visualCtrl) {
          textarea.value = visualCtrl.getMarkdown();
        }
        if (wasRequired && !textarea.value.trim()) {
          e.preventDefault();
          const st = form.querySelector("[data-bw-upload-status]");
          if (st) st.textContent = "Please write a message before posting.";
          form._bwComposer.focus();
        }
      });

      function applyFmt(kind) {
        if (activeMode === "visual" && visualCtrl) {
          visualCtrl.execFormat(kind);
          return;
        }
        const isBb = getActiveComposerFormat(form) === "smf_bbcode";
        const start = textarea.selectionStart || 0;
        const end = textarea.selectionEnd || 0;
        const selected = textarea.value.slice(start, end);
        const text = selected || "";

        let snippet = "";
        let selStart = null;
        let selEnd = null;
        if (kind === "bold") {
          const open = isBb ? "[b]" : "**";
          const close = isBb ? "[/b]" : "**";
          const inner = text || "bold text";
          snippet = open + inner + close;
          selStart = open.length;
          selEnd = open.length + inner.length;
        } else if (kind === "italic") {
          const open = isBb ? "[i]" : "*";
          const close = isBb ? "[/i]" : "*";
          const inner = text || "italic text";
          snippet = open + inner + close;
          selStart = open.length;
          selEnd = open.length + inner.length;
        } else if (kind === "strike") {
          const open = isBb ? "[s]" : "~~";
          const close = isBb ? "[/s]" : "~~";
          const inner = text || "strikethrough";
          snippet = open + inner + close;
          selStart = open.length;
          selEnd = open.length + inner.length;
        } else if (kind === "link") {
          const inner = text || "link text";
          snippet = isBb ? `[url=https://example.com]${inner}[/url]` : `[${inner}](https://example.com)`;
        } else if (kind === "image") {
          const inner = text || "https://example.com/image.jpg";
          snippet = isBb ? `[img]${inner}[/img]` : `![image](${inner})`;
        } else if (kind === "quote") {
          const inner = text || "quoted text";
          snippet = isBb ? `[quote]\n${inner}\n[/quote]\n` : `\n> ${inner.replace(/\n/g, "\n> ")}\n`;
        } else if (kind === "code") {
          const inner = text || "code here";
          snippet = isBb ? `[code]\n${inner}\n[/code]\n` : `\n\`\`\`\n${inner}\n\`\`\`\n`;
        } else if (kind === "list") {
          const lines = (text || "Item 1\nItem 2").split("\n");
          snippet = isBb
            ? `[list]\n${lines.map((l) => `[li]${l}[/li]`).join("\n")}\n[/list]\n`
            : `\n${lines.map((l) => `- ${l}`).join("\n")}\n`;
        } else if (kind === "spoiler") {
          const inner = text || "hidden details";
          snippet = `[spoiler]\n${inner}\n[/spoiler]\n`;
        }
        if (snippet) insertTextAtCursor(textarea, snippet, selStart, selEnd);
      }

      fmtButtons.forEach((btn) => {
        btn.addEventListener("mousedown", (e) => {
          if (activeMode === "visual") e.preventDefault();
        });
        btn.addEventListener("click", () => applyFmt(btn.getAttribute("data-bw-fmt")));
      });

      textarea.addEventListener("keydown", (e) => {
        if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey) {
          const k = e.key.toLowerCase();
          if (k === "b") {
            e.preventDefault();
            applyFmt("bold");
          } else if (k === "i") {
            e.preventDefault();
            applyFmt("italic");
          }
        }
      });

      toolbar.querySelectorAll("[data-bw-smiley-code]").forEach((btn) => {
        btn.addEventListener("click", () => {
          const code = btn.getAttribute("data-bw-smiley-code") || "";
          if (code) {
            if (activeMode === "visual" && visualCtrl) {
              visualCtrl.insertText(` ${code} `);
            } else {
              insertTextAtCursor(textarea, ` ${code} `);
            }
          }
          const pop = btn.closest("details");
          if (pop) pop.removeAttribute("open");
        });
      });

      if (visualTab) visualTab.addEventListener("click", () => setMode("visual", true));
      if (sourceTab) sourceTab.addEventListener("click", () => setMode("source", true));
      if (previewTab) previewTab.addEventListener("click", () => setMode("preview", false));
      if (fmtSel) fmtSel.addEventListener("change", updateVisualTabAvailability);

      updateVisualTabAvailability();
      if (preferredMode !== "source" && canUseVisual()) {
        setMode("visual", false);
      }
    });
  }

  function initThreadAndBoardPolish() {
    document.querySelectorAll("form[data-bw-autosubmit] select").forEach((sel) => {
      sel.addEventListener("change", () => {
        if (sel.form) sel.form.submit();
      });
    });

    document.querySelectorAll("[data-bw-copy-link]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const rel = btn.getAttribute("data-bw-copy-link") || "";
        const fullUrl = rel.startsWith("http") ? rel : `${window.location.origin}${rel}`;
        const orig = btn.textContent;
        try {
          await navigator.clipboard.writeText(fullUrl);
          btn.textContent = "Copied!";
        } catch (_) {
          btn.textContent = "Copy failed";
        }
        setTimeout(() => { btn.textContent = orig; }, 1600);
      });
    });

    document.querySelectorAll("[data-bw-quickquote]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const quoteUrl = btn.getAttribute("data-quote-url");
        const postId = btn.getAttribute("data-post-id") || "";
        const author = btn.getAttribute("data-author") || "Member";
        const textarea = document.querySelector("#bw-quick-reply-body") || document.querySelector("textarea[name='body_raw']");
        const form = textarea ? textarea.closest("[data-bw-composer-form]") : null;
        if (!textarea || !quoteUrl) return;
        const fmt = getActiveComposerFormat(form);
        const sep = quoteUrl.includes("?") ? "&" : "?";
        let quoteText = "";
        try {
          const resp = await fetch(`${quoteUrl}${sep}format=${encodeURIComponent(fmt)}`);
          if (resp.ok) {
            const data = await resp.json();
            quoteText = data.quote || "";
          }
        } catch (_) {}
        if (!quoteText) {
          const postEl = btn.closest(".bw-post");
          const bodyEl = postEl && postEl.querySelector(".bw-post-body");
          const fallback = (bodyEl ? bodyEl.innerText : "").trim().slice(0, 600);
          quoteText = fmt === "smf_bbcode"
            ? `[quote author=${author} link=post=${postId}]\n${fallback}\n[/quote]\n\n`
            : `> **@${author}** (#${postId}):\n> ${fallback.replace(/\n/g, "\n> ")}\n\n`;
        }
        if (form && form._bwComposer && form._bwComposer.isVisual()) {
          form._bwComposer.appendMarkdown(quoteText);
          const vp = form.querySelector("[data-bw-visual-pane]");
          if (vp) vp.scrollIntoView({ behavior: "smooth", block: "center" });
          form._bwComposer.focus();
        } else {
          if (textarea.value && !textarea.value.endsWith("\n")) {
            textarea.value += "\n";
          }
          textarea.value += quoteText;
          textarea.dispatchEvent(new Event("input", { bubbles: true }));
          textarea.scrollIntoView({ behavior: "smooth", block: "center" });
          textarea.focus();
        }
      });
    });
  }

  function initWebAuthnPasskeys() {
    const regBtn = document.querySelector("[data-bw-passkey-register]");
    const loginBtn = document.querySelector("[data-bw-passkey-login]");
    const statusEl = document.querySelector("[data-bw-passkey-status]");

    if (regBtn) {
      regBtn.addEventListener("click", async () => {
        if (!window.PublicKeyCredential) {
          if (statusEl) statusEl.textContent = "Passkeys are not supported in this browser.";
          return;
        }
        const csrf = regBtn.getAttribute("data-csrf") || "";
        const startUrl = regBtn.getAttribute("data-start-url");
        const finishUrl = regBtn.getAttribute("data-finish-url");
        const labelInput = document.querySelector("[data-bw-passkey-label]");
        try {
          if (statusEl) statusEl.textContent = "Touch your security key or biometric sensor...";
          const r1 = await fetch(startUrl, { method: "POST", headers: { "x-csrf-token": csrf } });
          if (!r1.ok) throw new Error("Failed to start registration");
          const opts = await r1.json();
          const challengeB64 = opts.challenge;
          opts.challenge = b64urlToBuf(opts.challenge);
          opts.user.id = b64urlToBuf(opts.user.id);
          opts.excludeCredentials = (opts.excludeCredentials || []).map((c) => ({ ...c, id: b64urlToBuf(c.id) }));
          const cred = await navigator.credentials.create({ publicKey: opts });
          const r2 = await fetch(finishUrl, {
            method: "POST",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({
              challenge: challengeB64,
              client_data_json: bufToB64url(cred.response.clientDataJSON),
              attestation_object: bufToB64url(cred.response.attestationObject),
              label: labelInput ? labelInput.value : "Passkey"
            })
          });
          if (!r2.ok) throw new Error("Passkey verification failed");
          window.location.reload();
        } catch (err) {
          if (statusEl) statusEl.textContent = err.message || "Passkey registration cancelled.";
        }
      });
    }

    if (loginBtn) {
      loginBtn.addEventListener("click", async () => {
        if (!window.PublicKeyCredential) {
          if (statusEl) statusEl.textContent = "Passkeys are not supported in this browser.";
          return;
        }
        const startUrl = loginBtn.getAttribute("data-start-url");
        const finishUrl = loginBtn.getAttribute("data-finish-url");
        const userInput = document.querySelector("input[name='identifier']");
        const nextInput = document.querySelector("input[name='next']");
        try {
          if (statusEl) statusEl.textContent = "Waiting for passkey...";
          const r1 = await fetch(startUrl, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ username: userInput ? userInput.value : "" })
          });
          if (!r1.ok) throw new Error("Failed to start passkey login");
          const opts = await r1.json();
          const challengeB64 = opts.challenge;
          opts.challenge = b64urlToBuf(opts.challenge);
          opts.allowCredentials = (opts.allowCredentials || []).map((c) => ({ ...c, id: b64urlToBuf(c.id) }));
          const assertion = await navigator.credentials.get({ publicKey: opts });
          const r2 = await fetch(finishUrl, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({
              challenge: challengeB64,
              credential_id: bufToB64url(assertion.rawId),
              client_data_json: bufToB64url(assertion.response.clientDataJSON),
              authenticator_data: bufToB64url(assertion.response.authenticatorData),
              signature: bufToB64url(assertion.response.signature),
              next: nextInput ? nextInput.value : null
            })
          });
          if (!r2.ok) throw new Error("Passkey sign-in failed");
          const res = await r2.json();
          window.location.assign(res.redirect || "/");
        } catch (err) {
          if (statusEl) statusEl.textContent = err.message || "Passkey login cancelled.";
        }
      });
    }
  }

  function isTypingTarget(el) {
    if (!el) return false;
    const tag = (el.tagName || "").toLowerCase();
    return tag === "input" || tag === "textarea" || tag === "select" || el.isContentEditable;
  }

  function initCommandPaletteAndKeys() {
    const dialog = document.getElementById("bw-palette-dialog");
    const input = document.getElementById("bw-palette-input");
    const list = document.getElementById("bw-palette-list");
    const paletteUrl = document.body.getAttribute("data-bw-palette-url");
    let items = null;
    let activeIdx = 0;

    function render(filter) {
      if (!list || !items) return;
      const q = (filter || "").trim().toLowerCase();
      const filtered = items.filter((it) =>
        !q || it.label.toLowerCase().includes(q) || it.group.toLowerCase().includes(q)
      );
      list.innerHTML = "";
      activeIdx = 0;
      filtered.slice(0, 25).forEach((it, idx) => {
        const li = document.createElement("li");
        li.className = "bw-palette-item" + (idx === 0 ? " is-active" : "");
        const a = document.createElement("a");
        a.href = it.url;
        const grp = document.createElement("span");
        grp.className = "bw-palette-group";
        grp.textContent = it.group;
        const lbl = document.createElement("span");
        lbl.textContent = it.label;
        a.appendChild(grp);
        a.appendChild(lbl);
        li.appendChild(a);
        list.appendChild(li);
      });
    }

    async function openPalette() {
      if (!dialog || !input) return;
      if (!items && paletteUrl) {
        try {
          const r = await fetch(paletteUrl, { headers: { accept: "application/json" } });
          if (r.ok) {
            const d = await r.json();
            items = d.items || [];
          }
        } catch (_) {
          items = [];
        }
      }
      if (typeof dialog.showModal === "function" && !dialog.open) {
        dialog.showModal();
      }
      input.value = "";
      render("");
      input.focus();
    }

    document.querySelectorAll("[data-bw-open-palette]").forEach((btn) => {
      btn.addEventListener("click", openPalette);
    });
    document.querySelectorAll("[data-bw-close-palette]").forEach((btn) => {
      btn.addEventListener("click", () => { if (dialog && dialog.open) dialog.close(); });
    });

    if (input && list && dialog) {
      input.addEventListener("input", () => render(input.value));
      input.addEventListener("keydown", (e) => {
        const rows = Array.from(list.querySelectorAll(".bw-palette-item"));
        if (!rows.length) return;
        if (e.key === "ArrowDown") {
          e.preventDefault();
          rows[activeIdx]?.classList.remove("is-active");
          activeIdx = (activeIdx + 1) % rows.length;
          rows[activeIdx]?.classList.add("is-active");
          rows[activeIdx]?.scrollIntoView({ block: "nearest" });
        } else if (e.key === "ArrowUp") {
          e.preventDefault();
          rows[activeIdx]?.classList.remove("is-active");
          activeIdx = (activeIdx - 1 + rows.length) % rows.length;
          rows[activeIdx]?.classList.add("is-active");
          rows[activeIdx]?.scrollIntoView({ block: "nearest" });
        } else if (e.key === "Enter") {
          const link = rows[activeIdx]?.querySelector("a");
          if (link) {
            e.preventDefault();
            window.location.assign(link.href);
          }
        }
      });
      dialog.addEventListener("click", (e) => {
        if (e.target === dialog) dialog.close();
      });
    }

    // Global keyboard shortcuts: Ctrl/Cmd+K, '/', and j/k post navigation
    let postIndex = -1;
    document.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        openPalette();
        return;
      }
      if (isTypingTarget(e.target) || (dialog && dialog.open)) return;
      if (e.key === "/") {
        e.preventDefault();
        openPalette();
      } else if (e.key === "j" || e.key === "k") {
        const posts = Array.from(document.querySelectorAll("#bw-post-list > article, #bw-post-list > details"));
        if (!posts.length) return;
        e.preventDefault();
        if (postIndex >= 0 && posts[postIndex]) posts[postIndex].classList.remove("bw-post--focused");
        postIndex = e.key === "j"
          ? Math.min(posts.length - 1, postIndex + 1)
          : Math.max(0, postIndex <= 0 ? 0 : postIndex - 1);
        posts[postIndex].classList.add("bw-post--focused");
        posts[postIndex].scrollIntoView({ behavior: "smooth", block: "start" });
      }
    });
  }

  function initLiveSseUpdates() {
    if (typeof window.EventSource !== "function") return;
    const baseUrl = document.body.getAttribute("data-bw-sse-url");
    if (!baseUrl) return;
    const banner = document.getElementById("bw-live-reply-banner");
    const bannerText = banner ? banner.querySelector("[data-bw-live-reply-text]") : null;
    const topicId = banner ? banner.getAttribute("data-bw-sse-topic") : null;
    const notifBadge = document.getElementById("bw-nav-notifs");
    if (!topicId && !notifBadge) return;

    const url = topicId ? `${baseUrl}?topic_id=${encodeURIComponent(topicId)}` : baseUrl;
    let newReplies = 0;
    try {
      const es = new EventSource(url);
      es.addEventListener("topic_reply", (ev) => {
        if (!banner || !bannerText) return;
        newReplies += 1;
        let author = "";
        try {
          const payload = JSON.parse(ev.data || "{}");
          if (payload.author_name) author = ` (latest by ${payload.author_name})`;
        } catch (_) {}
        bannerText.textContent = `${newReplies} new ${newReplies === 1 ? "reply" : "replies"}${author}`;
        banner.hidden = false;
      });
      es.addEventListener("user_alert", () => {
        if (!notifBadge) return;
        const cur = parseInt(notifBadge.textContent || "0", 10);
        const next = Number.isFinite(cur) ? cur + 1 : 1;
        notifBadge.textContent = String(next);
        notifBadge.setAttribute("data-count", String(next));
      });
    } catch (_) {}
  }

  function initReactionButtons() {
    document.querySelectorAll("[data-bw-reaction-form]").forEach((form) => {
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const btn = form.querySelector("button");
        const countEl = form.querySelector("[data-bw-rx-count]");
        const params = new URLSearchParams(new FormData(form));
        try {
          const resp = await fetch(form.action, {
            method: "POST",
            headers: { accept: "application/json" },
            body: params
          });
          if (!resp.ok) {
            form.submit();
            return;
          }
          const data = await resp.json();
          if (btn) btn.classList.toggle("bw-reaction-pill--active", Boolean(data.active));
          if (countEl && typeof data.count === "number") countEl.textContent = String(data.count);
        } catch (_) {
          form.submit();
        }
      });
    });
  }

  function initMentionAutocomplete() {
    const suggestUrl = document.body.getAttribute("data-bw-suggest-url");
    if (!suggestUrl) return;
    const textareas = document.querySelectorAll("textarea[name='body_raw']");
    if (!textareas.length) return;

    const menu = document.createElement("div");
    menu.className = "bw-mention-menu";
    menu.hidden = true;
    document.body.appendChild(menu);

    let activeTa = null;
    let activeStart = 0;
    let debounce = null;

    function hide() {
      menu.hidden = true;
      menu.innerHTML = "";
      activeTa = null;
    }

    function insertMention(username) {
      if (!activeTa) return;
      const pos = activeTa.selectionStart || 0;
      const val = activeTa.value;
      activeTa.value = val.slice(0, activeStart) + `@${username} ` + val.slice(pos);
      const nextPos = activeStart + username.length + 2;
      activeTa.focus();
      activeTa.setSelectionRange(nextPos, nextPos);
      hide();
    }

    textareas.forEach((ta) => {
      ta.addEventListener("input", () => {
        const pos = ta.selectionStart || 0;
        const before = ta.value.slice(0, pos);
        const m = before.match(/(?:^|\s)@([A-Za-z0-9_.-]{2,24})$/);
        if (!m) { hide(); return; }
        const query = m[1];
        activeTa = ta;
        activeStart = pos - query.length - 1;
        clearTimeout(debounce);
        debounce = setTimeout(async () => {
          try {
            const resp = await fetch(`${suggestUrl}?q=${encodeURIComponent(query)}`, {
              headers: { accept: "application/json" }
            });
            if (!resp.ok) { hide(); return; }
            const data = await resp.json();
            const users = data.users || [];
            if (!users.length) { hide(); return; }
            menu.innerHTML = "";
            users.forEach((u) => {
              const btn = document.createElement("button");
              btn.type = "button";
              btn.className = "bw-mention-item";
              btn.textContent = `@${u.username} (${u.display_name})`;
              btn.addEventListener("mousedown", (e) => {
                e.preventDefault();
                insertMention(u.username);
              });
              menu.appendChild(btn);
            });
            const rect = ta.getBoundingClientRect();
            menu.style.left = `${rect.left + window.scrollX}px`;
            menu.style.top = `${rect.bottom + window.scrollY + 4}px`;
            menu.hidden = false;
          } catch (_) {
            hide();
          }
        }, 160);
      });
      ta.addEventListener("blur", () => setTimeout(hide, 150));
    });
  }

  function initLocalTimes() {
    if (typeof Intl === "undefined" || typeof Intl.DateTimeFormat !== "function") return;
    let fmt;
    try {
      fmt = new Intl.DateTimeFormat(undefined, {
        year: "numeric",
        month: "short",
        day: "numeric",
        hour: "numeric",
        minute: "2-digit",
        timeZoneName: "short"
      });
    } catch (_) {
      return;
    }

    function apply(el, date) {
      if (Number.isNaN(date.getTime())) return;
      if (!el.getAttribute("title") && el.textContent) {
        el.setAttribute("title", el.textContent.trim());
      }
      el.textContent = fmt.format(date);
    }

    document.querySelectorAll("time[datetime]").forEach((el) => {
      const iso = el.getAttribute("datetime");
      if (!iso) return;
      apply(el, new Date(iso));
    });

    const clocks = document.querySelectorAll("time[data-bw-local-clock]");
    if (clocks.length) {
      const tick = () => {
        const now = new Date();
        const utcTitle = now.toISOString().slice(0, 16).replace("T", " ") + " UTC";
        clocks.forEach((el) => {
          el.setAttribute("datetime", now.toISOString());
          el.setAttribute("title", utcTitle);
          el.textContent = fmt.format(now);
        });
      };
      tick();
      setInterval(tick, 30000);
    }
  }

  function initEmbedClickToLoad() {
    document.querySelectorAll(".bw-embed-card[data-bw-yt-id], .bw-embed-card[data-bw-vimeo-id]").forEach((card) => {
      const playBox = card.querySelector(".bw-embed-play");
      if (!playBox) return;
      playBox.setAttribute("role", "button");
      playBox.setAttribute("tabindex", "0");

      const loadPlayer = () => {
        if (card.querySelector(".bw-embed-frame-wrap")) return;
        const ytId = card.getAttribute("data-bw-yt-id");
        const vimeoId = card.getAttribute("data-bw-vimeo-id");
        let src = "";
        let title = "Embedded video player";
        if (ytId && /^[A-Za-z0-9_-]{6,32}$/.test(ytId)) {
          src = `https://www.youtube-nocookie.com/embed/${encodeURIComponent(ytId)}?autoplay=1&rel=0`;
          title = "YouTube video player";
        } else if (vimeoId && /^[0-9]{4,16}$/.test(vimeoId)) {
          src = `https://player.vimeo.com/video/${encodeURIComponent(vimeoId)}?autoplay=1&dnt=1`;
          title = "Vimeo video player";
        } else {
          return;
        }
        const wrap = document.createElement("div");
        wrap.className = "bw-embed-frame-wrap";
        const iframe = document.createElement("iframe");
        iframe.src = src;
        iframe.title = title;
        iframe.loading = "lazy";
        iframe.allowFullscreen = true;
        iframe.referrerPolicy = "no-referrer";
        iframe.allow = "accelerometer; autoplay; encrypted-media; picture-in-picture";
        wrap.appendChild(iframe);
        playBox.replaceWith(wrap);
      };

      playBox.addEventListener("click", loadPlayer);
      playBox.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          loadPlayer();
        }
      });
    });
  }

  function initTopicRatingBar() {
    document.querySelectorAll("[data-bw-rating-bar]").forEach((bar) => {
      const form = bar.querySelector("form");
      const summaryEl = bar.querySelector("[data-bw-rating-summary]");
      const clearBtn = bar.querySelector("[data-bw-star-clear]");
      const stars = Array.from(bar.querySelectorAll("[data-bw-star]"));
      const rateUrl = bar.getAttribute("data-rate-url");
      const csrf = bar.getAttribute("data-csrf") || "";
      if (!form || !rateUrl) return;

      const renderStars = (userRating) => {
        stars.forEach((btn) => {
          const val = parseInt(btn.getAttribute("data-bw-star") || "0", 10);
          btn.classList.toggle("is-active", val > 0 && val <= userRating);
        });
        if (clearBtn) clearBtn.hidden = userRating <= 0;
        bar.setAttribute("data-user-rating", String(userRating));
      };

      form.addEventListener("submit", async (e) => {
        const submitter = e.submitter;
        if (!submitter || submitter.name !== "rating") return;
        e.preventDefault();
        const desired = submitter.value;
        const params = new URLSearchParams();
        params.set("_csrf", csrf);
        params.set("rating", desired);
        try {
          const resp = await fetch(rateUrl, {
            method: "POST",
            headers: { accept: "application/json" },
            body: params
          });
          if (!resp.ok) {
            form.submit();
            return;
          }
          const data = await resp.json();
          const ur = typeof data.user_rating === "number" ? data.user_rating : 0;
          renderStars(ur);
          if (summaryEl) {
            summaryEl.textContent = "";
            if (typeof data.count === "number" && data.count > 0) {
              const starSpan = document.createElement("span");
              starSpan.className = "bw-rating-star-icon";
              starSpan.setAttribute("aria-hidden", "true");
              starSpan.textContent = "\u2605 ";
              const strong = document.createElement("strong");
              strong.textContent = String(data.avg || "0.0");
              const countSpan = document.createElement("span");
              countSpan.className = "bw-rating-count";
              countSpan.textContent = ` (${data.count} ${data.count === 1 ? "rating" : "ratings"})`;
              summaryEl.appendChild(starSpan);
              summaryEl.appendChild(strong);
              summaryEl.appendChild(countSpan);
            } else {
              const noneSpan = document.createElement("span");
              noneSpan.className = "bw-rating-count";
              noneSpan.textContent = "No ratings yet";
              summaryEl.appendChild(noneSpan);
            }
          }
        } catch (_) {
          form.submit();
        }
      });
    });
  }

  function initGifPicker() {
    const dialog = document.getElementById("bw-gif-dialog");
    if (!dialog) return;
    const searchUrl = dialog.getAttribute("data-search-url");
    if (!searchUrl) return;
    const form = dialog.querySelector("[data-bw-gif-form]");
    const input = dialog.querySelector("[data-bw-gif-input]");
    const status = dialog.querySelector("[data-bw-gif-status]");
    const grid = dialog.querySelector("[data-bw-gif-grid]");
    const closeBtn = dialog.querySelector("[data-bw-gif-close]");
    let targetTextarea = null;

    function resolveFormat(ta) {
      const container = ta ? ta.closest("form") : null;
      const sel = container ? container.querySelector("select[name='body_format']") : null;
      return sel && sel.value === "smf_bbcode" ? "smf_bbcode" : "markdown";
    }

    function insertIntoTextarea(url, title) {
      const ta = targetTextarea || document.querySelector("textarea[name='body_raw']");
      if (!ta) return;
      const parentForm = ta.closest("[data-bw-composer-form]");
      if (parentForm && parentForm._bwComposer && parentForm._bwComposer.isVisual()) {
        parentForm._bwComposer.insertImage(url, title || "GIF");
        if (dialog.open) dialog.close();
        return;
      }
      const fmt = resolveFormat(ta);
      const safeTitle = (title || "GIF").replace(/[\[\]()]/g, "");
      const snippet = fmt === "smf_bbcode" ? `[img]${url}[/img]` : `![${safeTitle}](${url})`;
      const start = ta.selectionStart ?? ta.value.length;
      const end = ta.selectionEnd ?? ta.value.length;
      const before = ta.value.slice(0, start);
      const after = ta.value.slice(end);
      const padBefore = before.length > 0 && !before.endsWith("\n") && !before.endsWith(" ") ? "\n" : "";
      ta.value = before + padBefore + snippet + "\n" + after;
      const nextPos = before.length + padBefore.length + snippet.length + 1;
      ta.focus();
      ta.setSelectionRange(nextPos, nextPos);
      ta.dispatchEvent(new Event("input", { bubbles: true }));
      if (dialog.open) dialog.close();
    }

    async function loadGifs(queryText) {
      if (!grid || !status) return;
      status.textContent = queryText ? `Searching for "${queryText}"...` : "Loading library...";
      grid.textContent = "";
      try {
        const resp = await fetch(`${searchUrl}?q=${encodeURIComponent(queryText || "")}`, {
          headers: { accept: "application/json" }
        });
        if (!resp.ok) {
          status.textContent = "GIF picker is not available.";
          return;
        }
        const data = await resp.json();
        const items = Array.isArray(data.items) ? data.items : [];
        if (!items.length) {
          status.textContent = queryText
            ? "No matching GIFs or stickers found."
            : "Type a search term to find GIFs or stickers.";
          return;
        }
        status.textContent = `${items.length} result${items.length === 1 ? "" : "s"}`;
        items.forEach((item) => {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "bw-gif-item";
          btn.title = item.title || "Insert GIF";
          const img = document.createElement("img");
          img.src = item.preview_url;
          img.alt = item.title || "GIF";
          img.loading = "lazy";
          const cap = document.createElement("span");
          cap.textContent = item.title || "GIF";
          btn.appendChild(img);
          btn.appendChild(cap);
          btn.addEventListener("click", () => insertIntoTextarea(item.insert_url, item.title));
          grid.appendChild(btn);
        });
      } catch (_) {
        status.textContent = "Failed to load GIF results.";
      }
    }

    document.querySelectorAll("[data-bw-gif-open]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const sel = btn.getAttribute("data-target-textarea");
        targetTextarea = sel ? document.querySelector(sel) : document.querySelector("textarea[name='body_raw']");
        if (typeof dialog.showModal === "function") {
          dialog.showModal();
        } else {
          dialog.setAttribute("open", "");
        }
        if (input) input.focus();
        loadGifs(input ? input.value.trim() : "");
      });
    });

    if (closeBtn) {
      closeBtn.addEventListener("click", () => {
        if (dialog.open) dialog.close();
      });
    }
    dialog.addEventListener("click", (e) => {
      if (e.target === dialog && dialog.open) dialog.close();
    });
    if (form) {
      form.addEventListener("submit", (e) => {
        e.preventDefault();
        loadGifs(input ? input.value.trim() : "");
      });
    }
  }

  function initJumpToBoard() {
    document.querySelectorAll("select[data-bw-jump-board]").forEach((sel) => {
      sel.addEventListener("change", () => {
        const dest = sel.value;
        if (dest) {
          window.location.assign(dest);
        }
      });
    });
  }

  function initBulkModBar() {
    document.querySelectorAll("form[data-bw-bulk-form]").forEach((form) => {
      const selectAll = form.querySelector("[data-bw-bulk-all]");
      const items = () => Array.from(form.querySelectorAll("input[data-bw-bulk-item]"));
      const countEl = form.querySelector("[data-bw-bulk-count]");
      const actionSel = form.querySelector("[data-bw-bulk-action]");
      const destSel = form.querySelector("[data-bw-bulk-dest]");

      function syncCount() {
        const all = items();
        const checked = all.filter((cb) => cb.checked).length;
        if (countEl) countEl.textContent = String(checked);
        if (selectAll) {
          selectAll.checked = all.length > 0 && checked === all.length;
          selectAll.indeterminate = checked > 0 && checked < all.length;
        }
      }

      if (selectAll) {
        selectAll.addEventListener("change", () => {
          items().forEach((cb) => { cb.checked = selectAll.checked; });
          syncCount();
        });
      }
      form.addEventListener("change", (e) => {
        if (e.target && e.target.matches("input[data-bw-bulk-item]")) {
          syncCount();
        }
      });
      if (actionSel && destSel) {
        const toggleDest = () => {
          destSel.hidden = actionSel.value !== "move";
        };
        actionSel.addEventListener("change", toggleDest);
        toggleDest();
      }
      form.addEventListener("submit", (e) => {
        const checked = items().filter((cb) => cb.checked).length;
        const act = actionSel ? actionSel.value : "";
        if (!act || checked === 0) {
          e.preventDefault();
          return;
        }
        if (act === "delete" && !window.confirm(`Delete ${checked} selected topic${checked === 1 ? "" : "s"}?`)) {
          e.preventDefault();
        }
      });
      syncCount();
    });
  }

  function initInlineQuickEdit() {
    document.querySelectorAll("button[data-bw-quickedit]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const postId = btn.getAttribute("data-post-id");
        const dataUrl = btn.getAttribute("data-edit-data-url");
        const postUrl = btn.getAttribute("data-edit-post-url");
        const uploadUrl = btn.getAttribute("data-upload-url") || "";
        const csrf = btn.getAttribute("data-csrf") || "";
        if (!postId || !dataUrl || !postUrl) return;

        const postEl = btn.closest(".bw-post") || document.getElementById(`post-${postId}`);
        if (!postEl) return;
        const bodyEl = postEl.querySelector(`[data-bw-post-body="${postId}"]`);
        const slotEl = postEl.querySelector(`[data-bw-quickedit-slot="${postId}"]`);
        if (!bodyEl || !slotEl) return;

        if (!slotEl.hidden && slotEl.children.length > 0) {
          const taExisting = slotEl.querySelector("textarea");
          if (taExisting) taExisting.focus();
          return;
        }

        btn.disabled = true;
        try {
          const resp = await fetch(dataUrl, { headers: { accept: "application/json" } });
          if (!resp.ok) {
            window.location.assign(postUrl);
            return;
          }
          const data = await resp.json();
          const fmt = data.body_format || "markdown";
          const newAttachmentIds = [];
          const removeAttachmentIds = new Set();

          slotEl.textContent = "";
          const form = document.createElement("form");
          form.className = "bw-quickedit-form";
          form.method = "post";
          form.action = postUrl;

          const topBar = document.createElement("div");
          topBar.className = "bw-quickedit-toolbar";
          const fmtTag = document.createElement("span");
          fmtTag.className = "bw-badge";
          fmtTag.textContent = fmt === "smf_bbcode" ? "BBCode" : "Markdown";
          topBar.appendChild(fmtTag);

          const ta = document.createElement("textarea");
          ta.name = "body_raw";
          ta.rows = Math.min(18, Math.max(6, (data.body_raw || "").split("\n").length + 2));
          ta.required = true;
          ta.value = data.body_raw || "";

          const visualHost = document.createElement("div");
          visualHost.className = "bw-visual-editor";
          visualHost.hidden = true;

          const canVisualQe =
            fmt !== "smf_bbcode" &&
            Boolean(window.BoardwrightVisualEditor && typeof window.BoardwrightVisualEditor.create === "function");
          const preferredQeMode = (document.body.getAttribute("data-bw-composer-mode") || "visual").toLowerCase();
          let qeMode = "source";
          let qeVisual = null;
          const qeToolButtons = new Map();

          function syncQeButtons(state) {
            qeToolButtons.forEach((b, kind) => {
              b.classList.toggle("is-active", Boolean(state && state[kind]));
            });
          }

          let qeVisualTab = null;
          let qeSourceTab = null;
          function setQeMode(nextMode, doFocus) {
            if (nextMode === "visual" && !canVisualQe) nextMode = "source";
            if (qeMode === "visual" && qeVisual && nextMode !== "visual") {
              ta.value = qeVisual.getMarkdown();
            }
            qeMode = nextMode;
            if (qeVisualTab) {
              qeVisualTab.classList.toggle("bw-btn--primary", qeMode === "visual");
            }
            if (qeSourceTab) {
              qeSourceTab.classList.toggle("bw-btn--primary", qeMode === "source");
            }
            if (qeMode === "visual") {
              if (!qeVisual) {
                qeVisual = window.BoardwrightVisualEditor.create({
                  mountEl: visualHost,
                  placeholder: "Edit your post...",
                  initialMarkdown: ta.value,
                  onUpdate(md) { ta.value = md; },
                  onSelectionChange(st) { if (qeMode === "visual") syncQeButtons(st); },
                  onPasteFiles(files) { uploadFiles(files); },
                  onDropFiles(files) { uploadFiles(files); }
                });
              } else {
                qeVisual.setMarkdown(ta.value);
              }
              ta.hidden = true;
              ta.removeAttribute("required");
              visualHost.hidden = false;
              syncQeButtons(qeVisual.getActiveState());
              if (doFocus) qeVisual.focus();
            } else {
              visualHost.hidden = true;
              ta.hidden = false;
              ta.setAttribute("required", "");
              syncQeButtons(null);
              if (doFocus) ta.focus();
            }
          }

          if (canVisualQe) {
            qeVisualTab = document.createElement("button");
            qeVisualTab.type = "button";
            qeVisualTab.className = "bw-btn bw-btn--sm";
            qeVisualTab.textContent = "Visual";
            qeVisualTab.addEventListener("click", () => setQeMode("visual", true));
            qeSourceTab = document.createElement("button");
            qeSourceTab.type = "button";
            qeSourceTab.className = "bw-btn bw-btn--sm bw-btn--primary";
            qeSourceTab.textContent = "Source";
            qeSourceTab.addEventListener("click", () => setQeMode("source", true));
            topBar.appendChild(qeVisualTab);
            topBar.appendChild(qeSourceTab);
          }

          function wrapSelection(before, after, fallback) {
            const s = ta.selectionStart ?? ta.value.length;
            const e = ta.selectionEnd ?? ta.value.length;
            const sel = ta.value.slice(s, e) || fallback;
            ta.value = ta.value.slice(0, s) + before + sel + after + ta.value.slice(e);
            ta.focus();
            ta.setSelectionRange(s + before.length, s + before.length + sel.length);
          }

          const tools = fmt === "smf_bbcode"
            ? [
                ["bold", "Bold", "[b]", "[/b]", "bold"],
                ["italic", "Italic", "[i]", "[/i]", "italic"],
                ["code", "Code", "[code]", "[/code]", "code"],
                ["quote", "Quote", "[quote]", "[/quote]", "quote"],
              ]
            : [
                ["bold", "Bold", "**", "**", "bold"],
                ["italic", "Italic", "*", "*", "italic"],
                ["code", "Code", "`", "`", "code"],
                ["quote", "Quote", "\n> ", "\n", "quote"],
                ["spoiler", "Spoiler", "\n[spoiler]\n", "\n[/spoiler]\n", "hidden details"],
              ];
          tools.forEach(([kind, label, pre, post, ph]) => {
            const tb = document.createElement("button");
            tb.type = "button";
            tb.className = "bw-btn bw-btn--sm";
            tb.textContent = label;
            tb.addEventListener("mousedown", (e) => {
              if (qeMode === "visual") e.preventDefault();
            });
            tb.addEventListener("click", () => {
              if (qeMode === "visual" && qeVisual) {
                qeVisual.execFormat(kind);
              } else {
                wrapSelection(pre, post, ph);
              }
            });
            qeToolButtons.set(kind, tb);
            topBar.appendChild(tb);
          });

          const statusEl = document.createElement("div");
          statusEl.className = "bw-quickedit-status";
          statusEl.setAttribute("role", "status");

          let fileInput = null;
          if (data.can_upload && uploadUrl) {
            fileInput = document.createElement("input");
            fileInput.type = "file";
            fileInput.multiple = true;
            fileInput.hidden = true;
            const upBtn = document.createElement("button");
            upBtn.type = "button";
            upBtn.className = "bw-btn bw-btn--sm";
            upBtn.textContent = "Attach File";
            upBtn.addEventListener("click", () => fileInput.click());
            topBar.appendChild(upBtn);
            form.appendChild(fileInput);
          }

          form.appendChild(topBar);
          form.appendChild(visualHost);
          form.appendChild(ta);

          const tray = document.createElement("div");
          tray.className = "bw-attach-tray";
          const existingList = Array.isArray(data.attachments) ? data.attachments : [];

          function addAttachmentChip(att, isNew) {
            tray.hidden = false;
            const chip = document.createElement("div");
            chip.className = "bw-attach-chip";
            const info = document.createElement("div");
            info.className = "bw-attach-chip-info";
            const nm = document.createElement("span");
            nm.className = "bw-attach-chip-name";
            nm.textContent = `${att.filename} (${att.size_label || ""})`;
            info.appendChild(nm);
            chip.appendChild(info);

            const rmBtn = document.createElement("button");
            rmBtn.type = "button";
            rmBtn.className = "bw-btn bw-btn--sm";
            rmBtn.textContent = "Remove";
            rmBtn.addEventListener("click", () => {
              if (isNew) {
                const idx = newAttachmentIds.indexOf(att.id);
                if (idx >= 0) newAttachmentIds.splice(idx, 1);
                chip.remove();
              } else if (removeAttachmentIds.has(att.id)) {
                removeAttachmentIds.delete(att.id);
                chip.classList.remove("is-marked-remove");
                rmBtn.textContent = "Remove";
              } else {
                removeAttachmentIds.add(att.id);
                chip.classList.add("is-marked-remove");
                rmBtn.textContent = "Undo";
              }
            });
            chip.appendChild(rmBtn);
            tray.appendChild(chip);
          }

          if (existingList.length === 0) {
            tray.hidden = true;
          } else {
            existingList.forEach((a) => addAttachmentChip(a, false));
          }
          form.appendChild(tray);

          async function uploadFiles(files) {
            if (!data.can_upload || !uploadUrl || !files || !files.length) return;
            for (const file of Array.from(files)) {
              statusEl.textContent = `Uploading ${file.name}...`;
              const fd = new FormData();
              fd.append("_csrf", csrf);
              fd.append("file", file, file.name);
              try {
                const upResp = await fetch(uploadUrl, {
                  method: "POST",
                  headers: { "x-csrf-token": csrf },
                  body: fd
                });
                if (!upResp.ok) {
                  statusEl.textContent = `Upload failed for ${file.name}.`;
                  continue;
                }
                const upData = await upResp.json();
                newAttachmentIds.push(upData.id);
                addAttachmentChip(upData, true);
                if (upData.is_image && upData.url) {
                  if (qeMode === "visual" && qeVisual) {
                    qeVisual.insertImage(upData.url, upData.filename || "image");
                    ta.value = qeVisual.getMarkdown();
                  } else {
                    const snippet = fmt === "smf_bbcode"
                      ? `[img]${upData.url}[/img]`
                      : `![${(upData.filename || "image").replace(/[\[\]()]/g, "")}](${upData.url})`;
                    ta.value = (ta.value ? `${ta.value}\n` : "") + snippet + "\n";
                  }
                }
                statusEl.textContent = `Attached ${upData.filename}.`;
              } catch (_) {
                statusEl.textContent = `Upload failed for ${file.name}.`;
              }
            }
          }

          form._bwUploadFiles = (files) => {
        if (!files || !files.length) return;
        Array.from(files).forEach(uploadFile);
      };

      if (fileInput) {
            fileInput.addEventListener("change", () => {
              if (fileInput.files && fileInput.files.length) {
                uploadFiles(fileInput.files);
                fileInput.value = "";
              }
            });
          }
          ta.addEventListener("dragover", (ev) => {
            if (data.can_upload && ev.dataTransfer && ev.dataTransfer.types.includes("Files")) {
              ev.preventDefault();
              form.classList.add("is-dragover");
            }
          });
          ta.addEventListener("dragleave", () => form.classList.remove("is-dragover"));
          ta.addEventListener("drop", (ev) => {
            form.classList.remove("is-dragover");
            if (data.can_upload && ev.dataTransfer && ev.dataTransfer.files && ev.dataTransfer.files.length) {
              ev.preventDefault();
              uploadFiles(ev.dataTransfer.files);
            }
          });
          ta.addEventListener("paste", (ev) => {
            if (!data.can_upload || !ev.clipboardData) return;
            const pastedFiles = [];
            for (const item of Array.from(ev.clipboardData.items || [])) {
              if (item.kind === "file") {
                const f = item.getAsFile();
                if (f) pastedFiles.push(f);
              }
            }
            if (pastedFiles.length) {
              ev.preventDefault();
              uploadFiles(pastedFiles);
            }
          });

          const reasonInput = document.createElement("input");
          reasonInput.type = "text";
          reasonInput.name = "edit_reason";
          reasonInput.placeholder = "Optional edit reason...";
          reasonInput.value = data.edit_reason || "";
          reasonInput.className = "bw-quickedit-reason";
          form.appendChild(reasonInput);

          const actions = document.createElement("div");
          actions.className = "bw-quickedit-actions";
          const saveBtn = document.createElement("button");
          saveBtn.type = "submit";
          saveBtn.className = "bw-btn bw-btn--primary bw-btn--sm";
          saveBtn.textContent = "Save Changes";
          const cancelBtn = document.createElement("button");
          cancelBtn.type = "button";
          cancelBtn.className = "bw-btn bw-btn--sm";
          cancelBtn.textContent = "Cancel";
          cancelBtn.addEventListener("click", () => {
            if (qeVisual) {
              try { qeVisual.destroy(); } catch (_) {}
              qeVisual = null;
            }
            slotEl.hidden = true;
            slotEl.textContent = "";
            bodyEl.hidden = false;
          });
          actions.appendChild(saveBtn);
          actions.appendChild(cancelBtn);
          actions.appendChild(statusEl);
          form.appendChild(actions);

          form.addEventListener("submit", async (e) => {
            e.preventDefault();
            if (qeMode === "visual" && qeVisual) {
              ta.value = qeVisual.getMarkdown();
            }
            const raw = ta.value.trim();
            if (!raw) {
              statusEl.textContent = "Post body cannot be empty.";
              return;
            }
            saveBtn.disabled = true;
            statusEl.textContent = "Saving...";
            const params = new URLSearchParams();
            params.set("_csrf", csrf);
            params.set("body_raw", ta.value);
            params.set("edit_reason", reasonInput.value);
            if (newAttachmentIds.length) params.set("attachment_ids", newAttachmentIds.join(","));
            if (removeAttachmentIds.size) params.set("remove_attachment_ids", Array.from(removeAttachmentIds).join(","));

            try {
              const saveResp = await fetch(postUrl, {
                method: "POST",
                headers: {
                  accept: "application/json",
                  "x-csrf-token": csrf
                },
                body: params
              });
              if (!saveResp.ok) {
                const errText = await saveResp.text();
                statusEl.textContent = errText.slice(0, 180) || "Could not save edit. Your text is preserved.";
                saveBtn.disabled = false;
                return;
              }
              const res = await saveResp.json();
              if (res.attachments_changed) {
                window.location.hash = `post-${postId}`;
                window.location.reload();
                return;
              }
              bodyEl.innerHTML = res.body_html || "";
              let editedEl = postEl.querySelector(".bw-post-edited");
              if (res.edited_label) {
                if (!editedEl) {
                  editedEl = document.createElement("div");
                  editedEl.className = "bw-post-edited";
                  slotEl.insertAdjacentElement("afterend", editedEl);
                }
                const reasonSuffix = res.edit_reason ? ` — ${res.edit_reason}` : "";
                editedEl.textContent = `Last edited ${res.edited_label}${reasonSuffix}`;
              }
              slotEl.hidden = true;
              slotEl.textContent = "";
              bodyEl.hidden = false;
            } catch (_) {
              statusEl.textContent = "Network error saving edit. Your text is preserved.";
              saveBtn.disabled = false;
            }
          });

          slotEl.appendChild(form);
          bodyEl.hidden = true;
          slotEl.hidden = false;
          if (canVisualQe && preferredQeMode !== "source") {
            setQeMode("visual", true);
          } else {
            ta.focus();
          }
        } finally {
          btn.disabled = false;
        }
      });
    });
  }

  document.addEventListener("DOMContentLoaded", () => {
    initThemePicker();
    initLocalTimes();
    initCategoryCollapse();
    initIgnoreReveals();
    initCopyButtons();
    initMultiQuoteAndComposer();
    initLightbox();
    initEmbedClickToLoad();
    initTopicRatingBar();
    initGifPicker();
    initHighlightAndMultiQuote();
    initAutoSaveAndPasteUpload();
    initComposerToolbarAndPreview();
    initThreadAndBoardPolish();
    initJumpToBoard();
    initBulkModBar();
    initInlineQuickEdit();
    initWebAuthnPasskeys();
    initCommandPaletteAndKeys();
    initLiveSseUpdates();
    initReactionButtons();
    initMentionAutocomplete();
    initUnreadErgonomics();
  });

  function initUnreadErgonomics() {
    document.querySelectorAll("form[data-bw-quick-mark-read]").forEach((form) => {
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const btn = form.querySelector("button[type='submit']");
        const row = form.closest("tr");
        const topicId = Number(form.getAttribute("data-topic-id") || "0");
        if (btn) btn.disabled = true;
        try {
          const params = new URLSearchParams(new FormData(form));
          const resp = await fetch(form.action, {
            method: "POST",
            headers: { accept: "application/json" },
            body: params
          });
          if (!resp.ok) {
            form.submit();
            return;
          }
          const data = await resp.json();
          if (row) {
            row.classList.remove("is-unread");
            row.style.opacity = "0.45";
            setTimeout(() => row.remove(), 180);
          }
          if (typeof data.unread_badge === "string") {
            const badge = document.getElementById("bw-nav-unread");
            if (badge) {
              badge.textContent = data.unread_badge;
              badge.setAttribute("data-count", data.unread_badge);
            }
          }
          if (window._bwBroadcastSync) {
            window._bwBroadcastSync({ type: "topic_read", topic_id: topicId, unread_badge: data.unread_badge });
          }
        } catch (_) {
          form.submit();
        }
      });
    });

    document.addEventListener("submit", async (e) => {
      const form = e.target && e.target.closest ? e.target.closest("form[data-bw-mark-unread-form]") : null;
      if (!form) return;
      e.preventDefault();
      const btn = form.querySelector("button[type='submit']");
      if (btn) btn.disabled = true;
      try {
        const params = new URLSearchParams(new FormData(form));
        const resp = await fetch(form.action, {
          method: "POST",
          headers: { accept: "application/json" },
          body: params
        });
        if (!resp.ok) {
          form.submit();
          return;
        }
        const data = await resp.json();
        const flash = document.getElementById("bw-flash");
        if (flash) {
          const alert = document.createElement("div");
          alert.className = data.clamped_by_cutoff ? "bw-alert bw-alert--warn" : "bw-alert bw-alert--info";
          alert.textContent = data.message || "Marked unread from this post.";
          if (!data.clamped_by_cutoff && data.board_url) {
            const sep = document.createTextNode(" ");
            const link = document.createElement("a");
            link.href = data.board_url;
            link.textContent = "Return to board";
            alert.appendChild(sep);
            alert.appendChild(link);
          }
          flash.textContent = "";
          flash.appendChild(alert);
          alert.scrollIntoView({ behavior: "smooth", block: "nearest" });
        }
        if (typeof data.unread_badge === "string") {
          const badge = document.getElementById("bw-nav-unread");
          if (badge) {
            badge.textContent = data.unread_badge;
            badge.setAttribute("data-count", data.unread_badge);
          }
        }
        if (window._bwBroadcastSync) {
          window._bwBroadcastSync({
            type: "topic_unread",
            topic_id: data.topic_id,
            unread_badge: data.unread_badge
          });
        }
      } catch (_) {
        form.submit();
      } finally {
        if (btn) btn.disabled = false;
      }
    });
  }
})();
