import { Editor, Node, mergeAttributes } from "@tiptap/core";
import StarterKit from "@tiptap/starter-kit";
import Link from "@tiptap/extension-link";
import Image from "@tiptap/extension-image";
import Placeholder from "@tiptap/extension-placeholder";
import { Marked } from "marked";
import TurndownService from "turndown";

function escapeHtml(str) {
  return String(str || "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function isSafeUrl(url) {
  if (!url) return false;
  const trimmed = String(url).trim();
  if (trimmed.startsWith("/") && !trimmed.startsWith("//")) return true;
  if (/^https?:\/\//i.test(trimmed)) return true;
  if (/^mailto:/i.test(trimmed)) return true;
  return false;
}

const SpoilerBlock = Node.create({
  name: "spoiler",
  group: "block",
  content: "block+",
  defining: true,

  addAttributes() {
    return {
      title: {
        default: "Spoiler",
        parseHTML: (el) => el.getAttribute("data-spoiler-title") || "Spoiler",
        renderHTML: (attrs) => ({
          "data-spoiler-title": attrs.title || "Spoiler",
        }),
      },
    };
  },

  parseHTML() {
    return [
      { tag: "div[data-bw-spoiler]" },
      { tag: "details[data-bw-spoiler]" },
    ];
  },

  renderHTML({ HTMLAttributes }) {
    return [
      "div",
      mergeAttributes(HTMLAttributes, {
        class: "bw-visual-spoiler",
        "data-bw-spoiler": "1",
      }),
      0,
    ];
  },

  addCommands() {
    return {
      toggleSpoiler:
        () =>
        ({ commands }) => {
          return commands.toggleWrap(this.name);
        },
    };
  },
});

const safeMarked = new Marked({
  gfm: true,
  breaks: false,
  renderer: {
    html({ text }) {
      return escapeHtml(text);
    },
    link({ href, title, tokens }) {
      const inner = this.parser.parseInline(tokens);
      if (!isSafeUrl(href)) return inner;
      const tAttr = title ? ` title="${escapeHtml(title)}"` : "";
      return `<a href="${escapeHtml(href)}"${tAttr}>${inner}</a>`;
    },
    image({ href, title, text }) {
      if (!isSafeUrl(href)) return escapeHtml(text || "");
      const tAttr = title ? ` title="${escapeHtml(title)}"` : "";
      return `<img src="${escapeHtml(href)}" alt="${escapeHtml(text || "")}"${tAttr}>`;
    },
  },
});

function markdownToSafeHtml(md) {
  const src = String(md || "");
  if (!src.trim()) return "";

  const spoilers = [];
  const withTokens = src.replace(
    /\[spoiler(?:=([^\]]+))?\]([\s\S]*?)\[\/spoiler\]/gi,
    (_, rawTitle, inner) => {
      const title = (rawTitle || "Spoiler").trim() || "Spoiler";
      const innerHtml = safeMarked.parse(String(inner || "").trim());
      const idx = spoilers.length;
      spoilers.push(
        `<div class="bw-visual-spoiler" data-bw-spoiler="1" data-spoiler-title="${escapeHtml(title)}">${innerHtml}</div>`
      );
      return `\n\nBWSPOILERVISUAL${idx}END\n\n`;
    }
  );

  let html = String(safeMarked.parse(withTokens));
  spoilers.forEach((spHtml, idx) => {
    const token = `BWSPOILERVISUAL${idx}END`;
    html = html.replace(`<p>${token}</p>`, spHtml).replace(token, spHtml);
  });
  return html;
}

const turndown = new TurndownService({
  headingStyle: "atx",
  hr: "---",
  bulletListMarker: "-",
  codeBlockStyle: "fenced",
  emDelimiter: "*",
  strongDelimiter: "**",
});

turndown.addRule("strikethrough", {
  filter: ["del", "s", "strike"],
  replacement(content) {
    return content ? `~~${content}~~` : "";
  },
});

turndown.addRule("spoiler", {
  filter(node) {
    return (
      node.nodeName === "DIV" &&
      node.hasAttribute &&
      node.hasAttribute("data-bw-spoiler")
    );
  },
  replacement(content, node) {
    const title = node.getAttribute("data-spoiler-title");
    const open =
      title && title !== "Spoiler" ? `[spoiler=${title}]` : "[spoiler]";
    return `\n\n${open}\n${content.trim()}\n[/spoiler]\n\n`;
  },
});

turndown.addRule("cleanImage", {
  filter: "img",
  replacement(_, node) {
    const src = node.getAttribute("src") || "";
    if (!src) return "";
    const alt = (node.getAttribute("alt") || "").replace(/[\[\]()]/g, "");
    return `![${alt}](${src})`;
  },
});

function htmlToMarkdown(html) {
  const raw = String(html || "").trim();
  if (!raw || raw === "<p></p>") return "";
  return turndown
    .turndown(raw)
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

export function create(options) {
  const {
    mountEl,
    placeholder = "Write your message...",
    initialMarkdown = "",
    onUpdate = () => {},
    onSelectionChange = () => {},
    onPasteFiles = null,
    onDropFiles = null,
  } = options || {};

  if (!mountEl) {
    throw new Error("BoardwrightVisualEditor.create requires mountEl");
  }

  let suppressUpdate = false;

  const editor = new Editor({
    element: mountEl,
    extensions: [
      StarterKit.configure({
        heading: { levels: [2, 3, 4] },
      }),
      Link.configure({
        openOnClick: false,
        autolink: true,
        protocols: ["http", "https", "mailto"],
      }),
      Image.configure({
        inline: false,
        allowBase64: false,
      }),
      Placeholder.configure({
        placeholder,
      }),
      SpoilerBlock,
    ],
    content: markdownToSafeHtml(initialMarkdown),
    editorProps: {
      attributes: {
        class: "bw-visual-prose",
        role: "textbox",
        "aria-multiline": "true",
      },
      handlePaste(_, event) {
        if (!onPasteFiles || !event.clipboardData) return false;
        const files = [];
        for (const item of Array.from(event.clipboardData.items || [])) {
          if (item.kind === "file" && item.type.startsWith("image/")) {
            const f = item.getAsFile();
            if (f) files.push(f);
          }
        }
        if (files.length > 0) {
          event.preventDefault();
          onPasteFiles(files);
          return true;
        }
        return false;
      },
      handleDrop(_, event) {
        if (!onDropFiles || !event.dataTransfer) return false;
        const files = Array.from(event.dataTransfer.files || []);
        if (files.length > 0) {
          event.preventDefault();
          onDropFiles(files);
          return true;
        }
        return false;
      },
    },
    onUpdate({ editor: ed }) {
      if (suppressUpdate) return;
      onUpdate(htmlToMarkdown(ed.getHTML()));
      onSelectionChange(getActiveState(ed));
    },
    onSelectionUpdate({ editor: ed }) {
      onSelectionChange(getActiveState(ed));
    },
    onTransaction({ editor: ed }) {
      onSelectionChange(getActiveState(ed));
    },
  });

  function getActiveState(ed) {
    return {
      bold: ed.isActive("bold"),
      italic: ed.isActive("italic"),
      strike: ed.isActive("strike"),
      link: ed.isActive("link"),
      quote: ed.isActive("blockquote"),
      code: ed.isActive("codeBlock") || ed.isActive("code"),
      list: ed.isActive("bulletList") || ed.isActive("orderedList"),
      spoiler: ed.isActive("spoiler"),
    };
  }

  return {
    getMarkdown() {
      return htmlToMarkdown(editor.getHTML());
    },

    setMarkdown(md) {
      suppressUpdate = true;
      try {
        editor.commands.setContent(markdownToSafeHtml(md), false);
      } finally {
        suppressUpdate = false;
      }
      onSelectionChange(getActiveState(editor));
    },

    appendMarkdown(md) {
      const html = markdownToSafeHtml(md);
      if (!html) return;
      const cur = editor.getText().trim();
      if (!cur) {
        editor.commands.setContent(html, true);
      } else {
        editor
          .chain()
          .focus("end")
          .insertContent(html)
          .run();
      }
      onUpdate(htmlToMarkdown(editor.getHTML()));
    },

    insertText(text) {
      if (!text) return;
      editor.chain().focus().insertContent(String(text)).run();
      onUpdate(htmlToMarkdown(editor.getHTML()));
    },

    insertImage(url, alt) {
      if (!isSafeUrl(url)) return;
      editor
        .chain()
        .focus()
        .setImage({ src: url, alt: alt || "image" })
        .run();
      onUpdate(htmlToMarkdown(editor.getHTML()));
    },

    insertLink(url, text) {
      if (!isSafeUrl(url)) return;
      const { from, to } = editor.state.selection;
      if (from === to) {
        const label = escapeHtml(text || url);
        editor
          .chain()
          .focus()
          .insertContent(`<a href="${escapeHtml(url)}">${label}</a> `)
          .run();
      } else {
        editor.chain().focus().extendMarkRange("link").setLink({ href: url }).run();
      }
      onUpdate(htmlToMarkdown(editor.getHTML()));
    },

    execFormat(kind) {
      const chain = editor.chain().focus();
      switch (kind) {
        case "bold":
          chain.toggleBold().run();
          break;
        case "italic":
          chain.toggleItalic().run();
          break;
        case "strike":
          chain.toggleStrike().run();
          break;
        case "quote":
          chain.toggleBlockquote().run();
          break;
        case "code": {
          const { from, to } = editor.state.selection;
          if (from !== to && !editor.isActive("codeBlock")) {
            const selText = editor.state.doc.textBetween(from, to, "\n");
            if (!selText.includes("\n")) {
              chain.toggleCode().run();
              break;
            }
          }
          chain.toggleCodeBlock().run();
          break;
        }
        case "list":
          chain.toggleBulletList().run();
          break;
        case "spoiler":
          chain.toggleSpoiler().run();
          break;
        case "link": {
          const prev = editor.getAttributes("link").href || "https://";
          const url = window.prompt("Enter link URL (https://...):", prev);
          if (url === null) return;
          const clean = url.trim();
          if (!clean) {
            chain.unsetLink().run();
          } else if (isSafeUrl(clean)) {
            this.insertLink(clean, clean);
          }
          break;
        }
        case "image": {
          const url = window.prompt("Enter image URL (https://...):", "https://");
          if (url && isSafeUrl(url.trim())) {
            this.insertImage(url.trim(), "image");
          }
          break;
        }
        default:
          break;
      }
      onUpdate(htmlToMarkdown(editor.getHTML()));
      onSelectionChange(getActiveState(editor));
    },

    getActiveState() {
      return getActiveState(editor);
    },

    focus() {
      editor.commands.focus();
    },

    destroy() {
      editor.destroy();
    },
  };
}

export { markdownToSafeHtml, htmlToMarkdown };
