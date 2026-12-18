import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type FormEvent,
} from "react";
import { renderAsync } from "docx-preview";
import { EditorContent, useEditor } from "@tiptap/react";
import StarterKit from "@tiptap/starter-kit";
import { TextStyle, Color } from "@tiptap/extension-text-style";
import Highlight from "@tiptap/extension-highlight";
import TextAlign from "@tiptap/extension-text-align";
import ImageExt from "@tiptap/extension-image";
import Placeholder from "@tiptap/extension-placeholder";
import {
  Table,
  TableCell,
  TableHeader,
  TableRow,
} from "@tiptap/extension-table";
import {
  AlignCenter,
  AlignJustify,
  AlignLeft,
  AlignRight,
  Bold,
  Check,
  ChevronDown,
  ChevronUp,
  Download,
  Edit3,
  Eye,
  FilePlus2,
  FileWarning,
  Heading1,
  Heading2,
  Heading3,
  Highlighter,
  ImagePlus,
  Italic,
  List,
  ListOrdered,
  ListTree,
  Maximize2,
  Minimize2,
  Minus,
  Palette,
  Printer,
  Quote,
  Redo2,
  RefreshCw,
  Save,
  Search,
  Strikethrough,
  Table as TableIcon,
  Trash2,
  Underline as UnderlineIcon,
  Undo2,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import type { FsEntry } from "../../types/cloud";
import {
  fetchCloudFileBytes,
  isLegacyDocFile,
  saveCloudFileBytes,
  sniffUnexpectedTextError,
  splitParentAndName,
} from "../../utils/cloudBinary";
import {
  htmlToDocxBytes,
  parseWordBytesToHtml,
  type WordContainerFormat,
} from "../../utils/wordCodec";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";

interface WordDocumentViewerProps {
  entry: FsEntry;
  isFullscreen?: boolean;
  onToggleFullscreen?: () => void;
  onDirtyChange?: (dirty: boolean) => void;
  onEditingChange?: (editing: boolean) => void;
  onFileSaved?: (savedPath: string, parentDir: string, newSize: number, isNewCopy: boolean) => void;
  onToast: (msg: string) => void;
}

interface OutlineHeading {
  id: string;
  text: string;
  level: number;
  index: number;
}

const INK_PALETTE = [
  { label: "默认墨黑", value: "#18181B" },
  { label: "深海蓝", value: "#1D4ED8" },
  { label: "松石绿", value: "#15803D" },
  { label: "暖琥珀", value: "#B45309" },
  { label: "朱砂红", value: "#DC2626" },
  { label: "优雅紫", value: "#7C3AED" },
  { label: "雾灰", value: "#64748B" },
];

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function clearWordSearchHighlights(root: HTMLElement): void {
  root.querySelectorAll("mark.cg-word-match").forEach((mark) => {
    const parent = mark.parentNode;
    if (parent) {
      parent.replaceChild(document.createTextNode(mark.textContent || ""), mark);
      parent.normalize();
    }
  });
}

function applyWordSearchHighlights(root: HTMLElement, query: string): HTMLElement[] {
  clearWordSearchHighlights(root);
  const q = query.trim();
  if (!q) return [];

  const re = new RegExp(escapeRegExp(q), "gi");
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const textNodes: Text[] = [];
  let n: Node | null;
  while ((n = walker.nextNode())) {
    if (n.textContent && n.textContent.trim()) {
      textNodes.push(n as Text);
    }
  }

  const marks: HTMLElement[] = [];
  for (const textNode of textNodes) {
    const raw = textNode.textContent || "";
    re.lastIndex = 0;
    if (!re.test(raw)) continue;
    re.lastIndex = 0;
    const frag = document.createDocumentFragment();
    let last = 0;
    let m: RegExpExecArray | null;
    while ((m = re.exec(raw)) !== null) {
      if (m.index > last) {
        frag.appendChild(document.createTextNode(raw.slice(last, m.index)));
      }
      const mark = document.createElement("mark");
      mark.className = "cg-word-match";
      mark.textContent = m[0];
      frag.appendChild(mark);
      marks.push(mark);
      last = m.index + m[0].length;
      if (m[0].length === 0) break;
    }
    if (last < raw.length) {
      frag.appendChild(document.createTextNode(raw.slice(last)));
    }
    textNode.parentNode?.replaceChild(frag, textNode);
  }
  return marks;
}

export default function WordDocumentViewer({
  entry,
  isFullscreen = false,
  onToggleFullscreen,
  onDirtyChange,
  onEditingChange,
  onFileSaved,
  onToast,
}: WordDocumentViewerProps) {
  const pathMeta = useMemo(
    () => splitParentAndName(entry.full_path),
    [entry.full_path]
  );
  const isLegacyDoc = isLegacyDocFile(entry.name);

  const [mode, setMode] = useState<"read" | "edit">("read");
  const [loading, setLoading] = useState(true);
  const [loadingTip, setLoadingTip] = useState("正在加载 Word 文档...");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);

  const [docFormat, setDocFormat] = useState<WordContainerFormat>("docx");
  const [canDirectPreviewDocx, setCanDirectPreviewDocx] = useState(true);
  const [warnings, setWarnings] = useState<string[]>([]);
  const [docxBytes, setDocxBytes] = useState<Uint8Array | null>(null);
  const [editableHtml, setEditableHtml] = useState<string>("<p></p>");

  // 阅读缩放、大纲、页内搜索
  const [readZoom, setReadZoom] = useState(1);
  const [outlineOpen, setOutlineOpen] = useState(false);
  const [headings, setHeadings] = useState<OutlineHeading[]>([]);
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchMatchCount, setSearchMatchCount] = useState(0);
  const [activeMatchIdx, setActiveMatchIdx] = useState(0);
  const searchMarksRef = useRef<HTMLElement[]>([]);
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  // 编辑保存状态
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [lastSavedAt, setLastSavedAt] = useState<string | null>(null);
  const [saveAsOpen, setSaveAsOpen] = useState(false);
  const [saveAsName, setSaveAsName] = useState("");
  const [colorPickerOpen, setColorPickerOpen] = useState(false);
  const [wordStats, setWordStats] = useState({ chars: 0, paragraphs: 0 });
  const [editTargetName, setEditTargetName] = useState(entry.name);

  const docxHostRef = useRef<HTMLDivElement | null>(null);
  const readScrollRef = useRef<HTMLDivElement | null>(null);
  const editScrollRef = useRef<HTMLDivElement | null>(null);
  const imageInputRef = useRef<HTMLInputElement | null>(null);
  const suppressDirtyRef = useRef(false);

  // 向外层同步编辑态与脏状态，防止误关闭丢稿
  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  useEffect(() => {
    onEditingChange?.(mode === "edit");
    return () => onEditingChange?.(false);
  }, [mode, onEditingChange]);

  const editor = useEditor({
    extensions: [
      StarterKit.configure({
        heading: { levels: [1, 2, 3, 4] },
      }),
      TextStyle,
      Color,
      Highlight.configure({ multicolor: true }),
      TextAlign.configure({
        types: ["heading", "paragraph"],
      }),
      Table.configure({
        resizable: false,
      }),
      TableRow,
      TableHeader,
      TableCell,
      ImageExt.configure({
        allowBase64: true,
        inline: false,
      }),
      Placeholder.configure({
        placeholder: "开始输入或编辑 Word 文档正文...",
      }),
    ],
    content: "<p></p>",
    editorProps: {
      attributes: {
        class: "cg-word-editor-prose min-h-[680px]",
      },
    },
    onUpdate: ({ editor: ed }) => {
      if (!suppressDirtyRef.current) {
        setDirty(true);
      }
      const txt = ed.getText().replace(/\s+/g, "");
      const paras = Math.max(1, ed.state.doc.childCount);
      setWordStats({ chars: txt.length, paragraphs: paras });
    },
  });

  // 提取阅读或编辑画布的标题大纲
  const refreshOutline = useCallback(() => {
    const container =
      mode === "edit" ? editScrollRef.current : docxHostRef.current;
    if (!container) {
      setHeadings([]);
      return;
    }
    const found: OutlineHeading[] = [];
    const selector =
      mode === "edit"
        ? "h1, h2, h3, h4"
        : "h1, h2, h3, h4, p[class*='Heading'], p[class*='heading'], p[class*='Title'], p[class*='title']";
    const nodes = container.querySelectorAll<HTMLElement>(selector);
    nodes.forEach((el, idx) => {
      const text = (el.textContent || "").trim();
      if (!text || text.length > 120) return;
      let level = 1;
      const tag = el.tagName.toUpperCase();
      if (tag === "H2" || /heading2|heading_2|2/i.test(el.className)) level = 2;
      else if (tag === "H3" || /heading3|heading_3|3/i.test(el.className)) level = 3;
      else if (tag === "H4" || /heading4|heading_4|4/i.test(el.className)) level = 4;
      found.push({
        id: `wh-${idx}`,
        text,
        level,
        index: idx,
      });
    });
    setHeadings(found);
  }, [mode]);

  // 切换文件时重置状态并加载二进制
  useEffect(() => {
    let cancelled = false;
    setMode("read");
    setLoading(true);
    setLoadingTip("正在高速拉取 Word 文档...");
    setErrorMsg(null);
    setDirty(false);
    setLastSavedAt(null);
    setSaveAsOpen(false);
    setSearchOpen(false);
    setSearchQuery("");
    setReadZoom(1);
    setHeadings([]);
    setEditTargetName(
      isLegacyDoc ? `${pathMeta.stem}.docx` : entry.name
    );

    (async () => {
      try {
        const bytes = await fetchCloudFileBytes(entry.full_path, 80);
        if (cancelled) return;
        const unexpected = sniffUnexpectedTextError(bytes);
        if (unexpected && !isLegacyDoc) {
          throw new Error(unexpected);
        }
        setLoadingTip("正在解析 Word 版式与样式...");
        const parsed = await parseWordBytesToHtml(bytes);
        if (cancelled) return;

        setDocFormat(parsed.format);
        setCanDirectPreviewDocx(parsed.canDirectPreviewDocx);
        setWarnings(parsed.warnings);
        setEditableHtml(parsed.html);
        setDocxBytes(parsed.canDirectPreviewDocx ? bytes : null);
        setLoading(false);
      } catch (err) {
        if (!cancelled) {
          setErrorMsg(String(err));
          setLoading(false);
          onToast("Word 文档加载失败，请重试");
        }
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [entry.full_path, entry.name, isLegacyDoc, pathMeta.stem, reloadNonce, onToast]);

  // 同步内容进 TipTap 编辑器
  useEffect(() => {
    if (!editor || loading || errorMsg) return;
    suppressDirtyRef.current = true;
    editor.commands.setContent(editableHtml || "<p></p>", { emitUpdate: false });
    const txt = editor.getText().replace(/\s+/g, "");
    setWordStats({
      chars: txt.length,
      paragraphs: Math.max(1, editor.state.doc.childCount),
    });
    window.setTimeout(() => {
      suppressDirtyRef.current = false;
      if (mode === "edit") refreshOutline();
    }, 50);
  }, [editor, editableHtml, loading, errorMsg, mode, refreshOutline]);

  // 阅读模式下使用 docx-preview 高保真渲染 .docx 分页纸张
  useEffect(() => {
    if (loading || errorMsg || mode !== "read") return;
    const host = docxHostRef.current;
    if (!host) return;

    let cancelled = false;
    if (canDirectPreviewDocx && docxBytes) {
      host.innerHTML = "";
      const copy = new Uint8Array(docxBytes.byteLength);
      copy.set(docxBytes);
      renderAsync(copy.buffer, host, undefined, {
        className: "docx",
        inWrapper: true,
        ignoreWidth: false,
        ignoreHeight: false,
        ignoreFonts: false,
        breakPages: true,
        renderHeaders: true,
        renderFooters: true,
        renderFootnotes: true,
        useBase64URL: true,
      })
        .then(() => {
          if (!cancelled) {
            refreshOutline();
          }
        })
        .catch(() => {
          if (!cancelled && host) {
            // 若极少数非标 .docx 导致 docx-preview 异常，平滑回退至语义 HTML 纸张阅读
            host.innerHTML = `<div class="mx-auto my-4 max-w-[820px] rounded-xl bg-white p-8 shadow-sm ring-1 ring-black/[0.08] cg-word-editor-prose">${editableHtml}</div>`;
            refreshOutline();
          }
        });
    } else {
      // .doc 兼容格式或无原始 docxBytes 时，以整洁 A4 纸张渲染解析后的富文本
      host.innerHTML = `<div class="mx-auto my-4 max-w-[820px] rounded-xl bg-white p-8 shadow-sm ring-1 ring-black/[0.08] cg-word-editor-prose">${editableHtml}</div>`;
      refreshOutline();
    }

    return () => {
      cancelled = true;
    };
  }, [
    loading,
    errorMsg,
    mode,
    canDirectPreviewDocx,
    docxBytes,
    editableHtml,
    refreshOutline,
  ]);

  // 阅读模式页内关键词搜索高亮
  useEffect(() => {
    const host = docxHostRef.current;
    if (mode !== "read" || !host) {
      searchMarksRef.current = [];
      setSearchMatchCount(0);
      setActiveMatchIdx(0);
      return;
    }
    const timer = window.setTimeout(() => {
      const marks = applyWordSearchHighlights(host, searchQuery);
      searchMarksRef.current = marks;
      setSearchMatchCount(marks.length);
      setActiveMatchIdx(0);
      if (marks.length > 0) {
        marks[0].classList.add("cg-word-match-active");
        marks[0].scrollIntoView({ behavior: "smooth", block: "center" });
      }
    }, 150);
    return () => window.clearTimeout(timer);
  }, [searchQuery, mode, docxBytes, editableHtml]);

  const stepSearchMatch = useCallback(
    (delta: number) => {
      const marks = searchMarksRef.current;
      if (marks.length === 0) return;
      marks[activeMatchIdx]?.classList.remove("cg-word-match-active");
      const next = (activeMatchIdx + delta + marks.length) % marks.length;
      setActiveMatchIdx(next);
      marks[next]?.classList.add("cg-word-match-active");
      marks[next]?.scrollIntoView({ behavior: "smooth", block: "center" });
    },
    [activeMatchIdx]
  );

  // 保存文档核心函数（覆盖原文件 或 另存为新文件）
  const persistEditedDocx = useCallback(
    async (targetFileName: string, overwrite: boolean, isNewCopy: boolean) => {
      if (!editor || saving) return;
      const cleanName = targetFileName.trim();
      if (!cleanName) {
        onToast("请输入有效的文件名");
        return;
      }
      const finalName = /\.docx$/i.test(cleanName)
        ? cleanName
        : `${cleanName}.docx`;

      setSaving(true);
      try {
        const currentHtml = editor.getHTML();
        const outBytes = await htmlToDocxBytes(
          currentHtml,
          finalName.replace(/\.docx$/i, "")
        );
        const res = await saveCloudFileBytes({
          parentDir: pathMeta.parentDir,
          fileName: finalName,
          bytes: outBytes,
          overwrite,
        });

        setEditableHtml(currentHtml);
        setDocxBytes(outBytes);
        setCanDirectPreviewDocx(true);
        setDocFormat("docx");
        setDirty(false);
        setSaveAsOpen(false);
        const nowStr = new Date().toLocaleTimeString("zh-CN", {
          hour: "2-digit",
          minute: "2-digit",
          second: "2-digit",
        });
        setLastSavedAt(nowStr);
        if (!isNewCopy) {
          setEditTargetName(finalName);
        }
        onFileSaved?.(res.full_path, pathMeta.parentDir, res.size, isNewCopy);
        onToast(
          isNewCopy
            ? `已另存副本「${finalName}」到云盘`
            : `已保存「${finalName}」回云盘`
        );
      } catch (err) {
        onToast(`保存失败：${String(err)}`);
      } finally {
        setSaving(false);
      }
    },
    [editor, saving, pathMeta.parentDir, onFileSaved, onToast]
  );

  const handlePrimarySave = useCallback(() => {
    const isConvertingLegacy = isLegacyDoc && editTargetName !== entry.name;
    void persistEditedDocx(
      editTargetName,
      !isConvertingLegacy,
      isConvertingLegacy
    );
  }, [editTargetName, entry.name, isLegacyDoc, persistEditedDocx]);

  // 键盘快捷键：Ctrl+S 保存，Ctrl+F 阅读检索
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        if (mode === "edit") {
          e.preventDefault();
          e.stopPropagation();
          handlePrimarySave();
        }
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
        if (mode === "read") {
          e.preventDefault();
          e.stopPropagation();
          setSearchOpen(true);
          window.setTimeout(() => searchInputRef.current?.focus(), 30);
        }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [mode, handlePrimarySave]);

  // 进入编辑模式
  const enterEditMode = useCallback(() => {
    if (isLegacyDoc) {
      onToast(`已转为标准 .docx 编辑模式，保存时将生成「${pathMeta.stem}.docx」`);
    }
    setSearchOpen(false);
    setSearchQuery("");
    setMode("edit");
    window.setTimeout(() => {
      editor?.commands.focus("start");
      refreshOutline();
    }, 60);
  }, [editor, isLegacyDoc, onToast, pathMeta.stem, refreshOutline]);

  // 从编辑切回阅读模式（如未保存先同步当前编辑内容实时预览）
  const switchToReadMode = useCallback(async () => {
    if (editor && dirty) {
      const currentHtml = editor.getHTML();
      setEditableHtml(currentHtml);
      try {
        const previewBytes = await htmlToDocxBytes(
          currentHtml,
          editTargetName.replace(/\.docx$/i, "")
        );
        setDocxBytes(previewBytes);
        setCanDirectPreviewDocx(true);
      } catch {
        setCanDirectPreviewDocx(false);
      }
    }
    setMode("read");
  }, [editor, dirty, editTargetName]);

  // 导出 .docx 下载到本地
  const handleExportLocalDocx = async () => {
    try {
      let bytes = docxBytes;
      if (mode === "edit" && editor) {
        bytes = await htmlToDocxBytes(
          editor.getHTML(),
          editTargetName.replace(/\.docx$/i, "")
        );
      } else if (!bytes) {
        bytes = await htmlToDocxBytes(
          editableHtml,
          editTargetName.replace(/\.docx$/i, "")
        );
      }
      const copy = new Uint8Array(bytes.byteLength);
      copy.set(bytes);
      const blob = new Blob([copy], {
        type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = /\.docx$/i.test(editTargetName)
        ? editTargetName
        : `${pathMeta.stem}.docx`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 5000);
      onToast("已导出标准 .docx 文件");
    } catch (err) {
      onToast(`导出失败：${String(err)}`);
    }
  };

  // 打印当前 Word 文档
  const handlePrintWord = () => {
    const htmlContent =
      mode === "edit" && editor
        ? editor.getHTML()
        : docxHostRef.current?.innerHTML || editableHtml;
    const iframe = document.createElement("iframe");
    iframe.style.position = "fixed";
    iframe.style.right = "0";
    iframe.style.bottom = "0";
    iframe.style.width = "0";
    iframe.style.height = "0";
    iframe.style.border = "0";
    document.body.appendChild(iframe);
    const doc = iframe.contentDocument;
    if (!doc) {
      iframe.remove();
      onToast("无法初始化打印视图");
      return;
    }
    doc.open();
    doc.write(`<!doctype html><html><head><meta charset="utf-8"><title>${entry.name}</title><style>
      body { font-family: "Microsoft YaHei", "PingFang SC", sans-serif; color: #18181b; line-height: 1.75; margin: 20mm; }
      table { border-collapse: collapse; width: 100%; margin: 12px 0; }
      th, td { border: 1px solid #cbd5e1; padding: 6px 10px; }
      th { background: #f1f5f9; }
      img { max-width: 100%; height: auto; }
      blockquote { border-left: 3px solid #94a3b8; padding-left: 12px; color: #475569; }
    </style></head><body>${htmlContent}</body></html>`);
    doc.close();
    window.setTimeout(() => {
      try {
        iframe.contentWindow?.focus();
        iframe.contentWindow?.print();
      } catch {
        onToast("当前环境不支持直接打印");
      }
      window.setTimeout(() => iframe.remove(), 30_000);
    }, 180);
  };

  // 插入本地图片（DataURL，保存时自动编码进 .docx）
  const handleInsertImageFile = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || !editor) return;
    if (file.size > 10 * 1024 * 1024) {
      onToast("单张插入图片不能超过 10 MB");
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") {
        editor.chain().focus().setImage({ src: reader.result }).run();
      }
    };
    reader.readAsDataURL(file);
  };

  const jumpToHeading = (heading: OutlineHeading) => {
    const container =
      mode === "edit" ? editScrollRef.current : docxHostRef.current;
    if (!container) return;
    const selector =
      mode === "edit"
        ? "h1, h2, h3, h4"
        : "h1, h2, h3, h4, p[class*='Heading'], p[class*='heading'], p[class*='Title'], p[class*='title']";
    const nodes = container.querySelectorAll<HTMLElement>(selector);
    const target = nodes[heading.index];
    if (target) {
      target.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  };

  const handleSaveAsSubmit = (e: FormEvent) => {
    e.preventDefault();
    void persistEditedDocx(saveAsName, false, true);
  };

  const inTable = Boolean(editor?.isActive("table"));

  return (
    <div
      className={`liquid-glass-elevated flex h-full w-full flex-col overflow-hidden ${
        isFullscreen ? "rounded-none" : "rounded-[26px]"
      }`}
    >
      {/* 一级顶栏：阅读 / 编辑切换 + 核心文档动作 */}
      <div className="cg-divider cg-panel-header flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-3 py-2 text-xs sm:px-4">
        <div className="flex items-center gap-1.5">
          {/* 模式切换分段胶囊 */}
          <div className="liquid-pill-track flex items-center gap-0.5 rounded-xl p-0.5">
            <button
              type="button"
              disabled={loading || Boolean(errorMsg)}
              onClick={() => void switchToReadMode()}
              className={`cg-tap flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-xs font-semibold transition-colors disabled:opacity-40 ${
                mode === "read"
                  ? "cg-slot-thumb"
                  : "cg-text-muted hover:cg-text"
              }`}
            >
              <Eye className="h-3.5 w-3.5" />
              <span>阅读</span>
            </button>
            <button
              type="button"
              disabled={loading || Boolean(errorMsg)}
              onClick={enterEditMode}
              className={`cg-tap flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-xs font-semibold transition-colors disabled:opacity-40 ${
                mode === "edit"
                  ? "cg-ink-badge"
                  : "cg-text-muted hover:cg-text"
              }`}
            >
              <Edit3 className="h-3.5 w-3.5" />
              <span>{isLegacyDoc ? "转 .docx 编辑" : "编辑"}</span>
            </button>
          </div>

          {/* 标题大纲侧栏 */}
          <button
            type="button"
            disabled={loading || Boolean(errorMsg)}
            onClick={() => {
              setOutlineOpen((prev) => !prev);
              refreshOutline();
            }}
            className={`cg-tap flex h-7 items-center gap-1 rounded-xl px-2.5 text-xs font-medium disabled:opacity-40 ${
              outlineOpen ? "cg-ink-badge" : "cg-btn-secondary"
            }`}
            title="文档标题大纲"
          >
            <ListTree className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">大纲</span>
          </button>

          {/* 脏状态 / 保存时间提示 */}
          {dirty ? (
            <span className="inline-flex items-center gap-1 rounded-full bg-amber-50 px-2.5 py-0.5 text-[11px] font-semibold text-amber-700 ring-1 ring-amber-200/80">
              <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
              未保存
            </span>
          ) : lastSavedAt ? (
            <span className="hidden items-center gap-1 rounded-full bg-emerald-50 px-2.5 py-0.5 text-[11px] font-medium text-emerald-700 ring-1 ring-emerald-200/80 md:inline-flex">
              <Check className="h-3 w-3" />
              已保存 {lastSavedAt}
            </span>
          ) : null}
        </div>

        {/* 右侧控制区 */}
        <div className="flex items-center gap-1.5">
          {mode === "read" ? (
            <>
              <button
                type="button"
                disabled={loading || Boolean(errorMsg)}
                onClick={() => {
                  setSearchOpen((prev) => {
                    const next = !prev;
                    if (next) {
                      window.setTimeout(() => searchInputRef.current?.focus(), 30);
                    } else {
                      setSearchQuery("");
                    }
                    return next;
                  });
                }}
                className={`cg-tap flex h-7 items-center gap-1 rounded-xl px-2.5 text-xs font-medium disabled:opacity-40 ${
                  searchOpen ? "cg-ink-badge" : "cg-btn-secondary"
                }`}
                title="全文查找 (Ctrl+F)"
              >
                <Search className="h-3.5 w-3.5" />
                <span className="hidden md:inline">搜索</span>
              </button>

              <div className="liquid-pill-track flex items-center gap-0.5 rounded-xl p-0.5">
                <button
                  type="button"
                  onClick={() =>
                    setReadZoom((z) => Math.max(0.6, +(z - 0.1).toFixed(2)))
                  }
                  className="cg-tap cg-text-muted hover:cg-text flex h-7 w-7 items-center justify-center rounded-lg"
                  title="缩小"
                >
                  <ZoomOut className="h-3.5 w-3.5" />
                </button>
                <button
                  type="button"
                  onClick={() => setReadZoom(1)}
                  className="cg-tap cg-num cg-slot-thumb h-7 rounded-lg px-2 font-mono text-[11px] font-semibold"
                  title="恢复 100%"
                >
                  {Math.round(readZoom * 100)}%
                </button>
                <button
                  type="button"
                  onClick={() =>
                    setReadZoom((z) => Math.min(2, +(z + 0.1).toFixed(2)))
                  }
                  className="cg-tap cg-text-muted hover:cg-text flex h-7 w-7 items-center justify-center rounded-lg"
                  title="放大"
                >
                  <ZoomIn className="h-3.5 w-3.5" />
                </button>
              </div>

              <button
                type="button"
                disabled={loading || Boolean(errorMsg)}
                onClick={handlePrintWord}
                className="cg-btn-secondary hidden h-7 w-7 items-center justify-center rounded-xl disabled:opacity-40 sm:flex"
                title="打印文档"
              >
                <Printer className="h-3.5 w-3.5" />
              </button>
            </>
          ) : (
            <>
              <button
                type="button"
                disabled={saving}
                onClick={() => {
                  setSaveAsName(`${pathMeta.stem}-已编辑.docx`);
                  setSaveAsOpen((v) => !v);
                }}
                className="cg-btn-secondary flex h-7 items-center gap-1 rounded-xl px-2.5 text-xs font-semibold disabled:opacity-40"
                title="另存为同目录新 .docx 副本（不覆盖原文件）"
              >
                <FilePlus2 className="h-3.5 w-3.5" />
                <span className="hidden sm:inline">另存副本</span>
              </button>

              <button
                type="button"
                disabled={saving}
                onClick={() => void handleExportLocalDocx()}
                className="cg-btn-secondary hidden h-7 items-center gap-1 rounded-xl px-2.5 text-xs font-medium disabled:opacity-40 md:flex"
                title="导出 .docx 到本地"
              >
                <Download className="h-3.5 w-3.5" />
                <span>导出</span>
              </button>

              <button
                type="button"
                disabled={saving}
                onClick={handlePrimarySave}
                className="cg-btn-primary flex h-7 items-center gap-1.5 rounded-xl px-3 text-xs font-semibold disabled:opacity-50"
                title="保存回云盘 (Ctrl+S)"
              >
                <Save className="h-3.5 w-3.5" />
                <span>
                  {saving
                    ? "保存中..."
                    : isLegacyDoc
                    ? "保存为 .docx"
                    : "保存回云盘"}
                </span>
              </button>
            </>
          )}

          {onToggleFullscreen && (
            <button
              type="button"
              onClick={onToggleFullscreen}
              className="cg-btn-secondary flex h-7 w-7 items-center justify-center rounded-xl"
              title={isFullscreen ? "退出沉浸全屏" : "沉浸全屏"}
            >
              {isFullscreen ? (
                <Minimize2 className="h-3.5 w-3.5" />
              ) : (
                <Maximize2 className="h-3.5 w-3.5" />
              )}
            </button>
          )}
        </div>
      </div>

      {/* 另存副本内嵌浮条 */}
      {mode === "edit" && saveAsOpen && (
        <form
          onSubmit={handleSaveAsSubmit}
          className="cg-divider cg-panel-header flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-3 py-2 text-xs sm:px-4"
        >
          <div className="flex flex-1 items-center gap-2">
            <span className="cg-text shrink-0 font-semibold">另存副本到当前目录：</span>
            <input
              type="text"
              value={saveAsName}
              onChange={(e) => setSaveAsName(e.target.value)}
              placeholder="输入新文件名（自动补全 .docx）"
              autoFocus
              className="cg-well min-w-[200px] flex-1 rounded-lg px-2.5 py-1 text-xs"
            />
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="submit"
              disabled={saving}
              className="cg-btn-primary rounded-lg px-3 py-1 text-xs font-semibold disabled:opacity-50"
            >
              确认另存
            </button>
            <button
              type="button"
              onClick={() => setSaveAsOpen(false)}
              className="cg-btn-ghost rounded-lg px-2 py-1 text-xs"
            >
              取消
            </button>
          </div>
        </form>
      )}

      {/* 阅读模式搜索条 */}
      {mode === "read" && searchOpen && !loading && !errorMsg && (
        <div className="cg-divider cg-panel-header flex shrink-0 items-center justify-between gap-2 border-b px-3 py-2 text-xs sm:px-4">
          <div className="flex flex-1 items-center gap-2">
            <Search className="cg-text-muted h-3.5 w-3.5 shrink-0" />
            <input
              ref={searchInputRef}
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  stepSearchMatch(e.shiftKey ? -1 : 1);
                } else if (e.key === "Escape") {
                  setSearchOpen(false);
                  setSearchQuery("");
                }
              }}
              placeholder="搜索 Word 正文关键词（Enter 下一处）..."
              className="cg-text w-full bg-transparent text-xs outline-none placeholder:text-[var(--cg-text-muted)]"
            />
          </div>
          <div className="flex shrink-0 items-center gap-1">
            <span className="cg-num cg-text-muted font-mono text-[11px]">
              {searchQuery.trim()
                ? searchMatchCount > 0
                  ? `${activeMatchIdx + 1} / ${searchMatchCount}`
                  : "0 处匹配"
                : ""}
            </span>
            <button
              type="button"
              disabled={searchMatchCount === 0}
              onClick={() => stepSearchMatch(-1)}
              className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg disabled:opacity-35"
              title="上一处"
            >
              <ChevronUp className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              disabled={searchMatchCount === 0}
              onClick={() => stepSearchMatch(1)}
              className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg disabled:opacity-35"
              title="下一处"
            >
              <ChevronDown className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => {
                setSearchOpen(false);
                setSearchQuery("");
              }}
              className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      )}

      {/* 编辑模式富文本排版工具栏 */}
      {mode === "edit" && editor && !loading && !errorMsg && (
        <div className="cg-divider cg-panel-header relative flex shrink-0 flex-wrap items-center gap-1 border-b px-3 py-1.5 text-xs sm:px-4">
          {/* 撤销重做 */}
          <div className="flex items-center gap-0.5 pr-1.5 border-r cg-divider">
            <button
              type="button"
              disabled={!editor.can().undo()}
              onClick={() => editor.chain().focus().undo().run()}
              className="cg-btn-ghost flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-35"
              title="撤销 (Ctrl+Z)"
            >
              <Undo2 className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              disabled={!editor.can().redo()}
              onClick={() => editor.chain().focus().redo().run()}
              className="cg-btn-ghost flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-35"
              title="重做 (Ctrl+Y)"
            >
              <Redo2 className="h-3.5 w-3.5" />
            </button>
          </div>

          {/* 标题级别 */}
          <div className="flex items-center gap-0.5 pr-1.5 border-r cg-divider">
            <button
              type="button"
              onClick={() => editor.chain().focus().setParagraph().run()}
              className={`cg-tap flex h-7 items-center justify-center rounded-lg px-2 text-[11px] font-semibold ${
                editor.isActive("paragraph") && !editor.isActive("heading")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="正文段落"
            >
              正文
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleHeading({ level: 1 }).run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("heading", { level: 1 })
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="一级标题"
            >
              <Heading1 className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleHeading({ level: 2 }).run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("heading", { level: 2 })
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="二级标题"
            >
              <Heading2 className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleHeading({ level: 3 }).run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("heading", { level: 3 })
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="三级标题"
            >
              <Heading3 className="h-3.5 w-3.5" />
            </button>
          </div>

          {/* 字体行内格式 */}
          <div className="flex items-center gap-0.5 pr-1.5 border-r cg-divider">
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleBold().run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("bold")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="加粗 (Ctrl+B)"
            >
              <Bold className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleItalic().run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("italic")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="斜体 (Ctrl+I)"
            >
              <Italic className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleUnderline().run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("underline")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="下划线 (Ctrl+U)"
            >
              <UnderlineIcon className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleStrike().run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("strike")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="删除线"
            >
              <Strikethrough className="h-3.5 w-3.5" />
            </button>

            {/* 文字颜色 */}
            <div className="relative">
              <button
                type="button"
                onClick={() => setColorPickerOpen((v) => !v)}
                className="cg-tap cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08] flex h-7 w-7 items-center justify-center rounded-lg"
                title="文字颜色"
              >
                <Palette className="h-3.5 w-3.5" />
              </button>
              {colorPickerOpen && (
                <div className="liquid-glass-elevated absolute top-8 left-0 z-30 flex items-center gap-1.5 rounded-xl p-2">
                  {INK_PALETTE.map((swatch) => (
                    <button
                      key={swatch.value}
                      type="button"
                      onClick={() => {
                        editor.chain().focus().setColor(swatch.value).run();
                        setColorPickerOpen(false);
                      }}
                      style={{ backgroundColor: swatch.value }}
                      className="cg-tap h-5 w-5 rounded-full ring-1 ring-black/15"
                      title={swatch.label}
                    />
                  ))}
                  <button
                    type="button"
                    onClick={() => {
                      editor.chain().focus().unsetColor().run();
                      setColorPickerOpen(false);
                    }}
                    className="cg-text-muted hover:cg-text ml-1 text-[10px] font-medium"
                  >
                    重置
                  </button>
                </div>
              )}
            </div>

            <button
              type="button"
              onClick={() =>
                editor.chain().focus().toggleHighlight({ color: "#FEF08A" }).run()
              }
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("highlight")
                  ? "bg-amber-100 text-amber-800"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="荧光高亮"
            >
              <Highlighter className="h-3.5 w-3.5" />
            </button>
          </div>

          {/* 对齐 */}
          <div className="flex items-center gap-0.5 pr-1.5 border-r cg-divider">
            <button
              type="button"
              onClick={() => editor.chain().focus().setTextAlign("left").run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive({ textAlign: "left" })
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="左对齐"
            >
              <AlignLeft className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().setTextAlign("center").run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive({ textAlign: "center" })
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="居中对齐"
            >
              <AlignCenter className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().setTextAlign("right").run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive({ textAlign: "right" })
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="右对齐"
            >
              <AlignRight className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().setTextAlign("justify").run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive({ textAlign: "justify" })
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="两端对齐"
            >
              <AlignJustify className="h-3.5 w-3.5" />
            </button>
          </div>

          {/* 列表、引用、表格、图片 */}
          <div className="flex items-center gap-0.5">
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleBulletList().run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("bulletList")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="无序列表"
            >
              <List className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleOrderedList().run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("orderedList")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="有序列表"
            >
              <ListOrdered className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().toggleBlockquote().run()}
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                editor.isActive("blockquote")
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="引用段落"
            >
              <Quote className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => editor.chain().focus().setHorizontalRule().run()}
              className="cg-tap cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08] flex h-7 w-7 items-center justify-center rounded-lg"
              title="插入分隔线"
            >
              <Minus className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() =>
                editor
                  .chain()
                  .focus()
                  .insertTable({ rows: 3, cols: 3, withHeaderRow: true })
                  .run()
              }
              className={`cg-tap flex h-7 w-7 items-center justify-center rounded-lg ${
                inTable
                  ? "cg-ink-tint-strong"
                  : "cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08]"
              }`}
              title="插入 3×3 表格"
            >
              <TableIcon className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => imageInputRef.current?.click()}
              className="cg-tap cg-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.08] flex h-7 w-7 items-center justify-center rounded-lg"
              title="插入本地图片"
            >
              <ImagePlus className="h-3.5 w-3.5" />
            </button>
            <input
              ref={imageInputRef}
              type="file"
              accept="image/png,image/jpeg,image/webp,image/gif"
              className="hidden"
              onChange={handleInsertImageFile}
            />
          </div>

          {/* 当光标处于表格内时展示紧凑表格行/列微调工具 */}
          {inTable && (
            <div className="cg-surface-subtle ml-1 flex items-center gap-1 rounded-lg px-2 py-0.5 text-[11px]">
              <button
                type="button"
                onClick={() => editor.chain().focus().addRowAfter().run()}
                className="cg-text hover:underline"
              >
                +行
              </button>
              <button
                type="button"
                onClick={() => editor.chain().focus().deleteRow().run()}
                className="cg-text-muted hover:cg-text"
              >
                -行
              </button>
              <span className="cg-text-subtle opacity-40">|</span>
              <button
                type="button"
                onClick={() => editor.chain().focus().addColumnAfter().run()}
                className="cg-text hover:underline"
              >
                +列
              </button>
              <button
                type="button"
                onClick={() => editor.chain().focus().deleteColumn().run()}
                className="cg-text-muted hover:cg-text"
              >
                -列
              </button>
              <span className="cg-text-subtle opacity-40">|</span>
              <button
                type="button"
                onClick={() => editor.chain().focus().deleteTable().run()}
                className="inline-flex items-center gap-0.5 text-rose-600 hover:underline"
                title="删除整个表格"
              >
                <Trash2 className="h-3 w-3" />
                删表
              </button>
            </div>
          )}
        </div>
      )}

      {/* 温和提示条（旧版 .doc 或样式提示） */}
      {!loading && !errorMsg && warnings.length > 0 && (
        <div className="cg-divider flex shrink-0 items-center justify-between gap-2 border-b bg-amber-50/75 px-4 py-1.5 text-[11px] text-amber-800">
          <span className="truncate">{warnings[0]}</span>
          <button
            type="button"
            onClick={() => setWarnings([])}
            className="shrink-0 text-amber-700/70 hover:text-amber-900"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      )}

      {/* 主体：可选标题大纲侧栏 + 阅读/编辑纸张工作区 */}
      <div className="relative flex min-h-0 flex-1 overflow-hidden">
        {outlineOpen && !loading && !errorMsg && (
          <aside className="cg-divider cg-panel-sidebar z-20 flex w-[200px] shrink-0 flex-col border-r sm:w-[228px]">
            <div className="cg-divider cg-text shrink-0 border-b px-3 py-2 text-xs font-semibold">
              文档目录大纲
            </div>
            <div className="flex-1 overflow-auto p-2">
              {headings.length === 0 ? (
                <div className="cg-text-muted px-2 py-8 text-center text-[11px] leading-relaxed">
                  当前文档未检测到 H1~H4 标题结构
                </div>
              ) : (
                <div className="space-y-0.5">
                  {headings.map((h) => (
                    <button
                      key={h.id}
                      type="button"
                      onClick={() => jumpToHeading(h)}
                      style={{ paddingLeft: `${8 + (h.level - 1) * 12}px` }}
                      className="cg-tap cg-text-strong block w-full truncate rounded-lg py-1.5 pr-2 text-left text-xs transition-colors hover:bg-white/40 dark:hover:bg-white/[0.06]"
                    >
                      {h.text}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </aside>
        )}

        {/* 中央工作画布 */}
        {loading ? (
          <div className="cg-surface-subtle cg-text-muted flex flex-1 flex-col items-center justify-center gap-3 text-xs">
            <DirectoryReadLoader
              variant="waveform"
              size={26}
              className="cg-text"
            />
            <span>{loadingTip}</span>
          </div>
        ) : errorMsg ? (
          <div className="cg-surface-subtle flex flex-1 items-start justify-center overflow-auto p-6">
            <div className="cg-card mt-12 max-w-lg rounded-3xl p-6 text-center">
              <div className="cg-icon-lens mx-auto flex h-12 w-12 items-center justify-center rounded-2xl">
                <FileWarning className="cg-text h-5 w-5" />
              </div>
              <div className="cg-text mt-3.5 text-sm font-bold">
                无法打开该 Word 文档
              </div>
              <p className="cg-well cg-text-muted mt-2 max-h-28 overflow-auto rounded-xl p-3 text-left font-mono text-[11px] leading-relaxed break-all select-text">
                {errorMsg}
              </p>
              <div className="mt-4 flex items-center justify-center gap-2">
                <button
                  type="button"
                  onClick={() => setReloadNonce((n) => n + 1)}
                  className="cg-btn-primary inline-flex items-center gap-1.5 rounded-full px-4 py-2 text-xs font-semibold"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  <span>重新加载</span>
                </button>
              </div>
            </div>
          </div>
        ) : mode === "read" ? (
          <div
            ref={readScrollRef}
            className="cg-surface-subtle flex-1 overflow-auto px-2 py-3 sm:px-5 sm:py-4"
          >
            <div
              style={{
                transform: readZoom === 1 ? undefined : `scale(${readZoom})`,
                transformOrigin: "top center",
                width: readZoom > 1 ? `${Math.round(100 / readZoom)}%` : "100%",
                marginInline: "auto",
              }}
              className="cg-docx-preview-host"
              ref={docxHostRef}
            />
          </div>
        ) : (
          <div
            ref={editScrollRef}
            className="cg-surface-subtle flex-1 overflow-auto px-2.5 py-4 sm:px-6 sm:py-6"
            onClick={() => {
              if (colorPickerOpen) setColorPickerOpen(false);
            }}
          >
            <div className="mx-auto min-h-[840px] w-full max-w-[820px] rounded-2xl bg-white px-5 py-7 shadow-[0_12px_34px_-12px_rgba(36,62,124,0.16)] sm:px-14 sm:py-12">
              <EditorContent editor={editor} />
            </div>
          </div>
        )}
      </div>

      {/* 底部轻量状态条 */}
      {!loading && !errorMsg && (
        <div className="cg-divider cg-panel-header flex shrink-0 items-center justify-between gap-2 border-t px-4 py-1.5 text-[11px]">
          <div className="cg-text-muted flex items-center gap-2.5">
            <span className="rounded-md bg-black/[0.045] px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase">
              {docFormat === "docx" ? "DOCX" : docFormat.toUpperCase()}
            </span>
            <span className="cg-num font-mono">
              {wordStats.chars} 字 · {wordStats.paragraphs} 段
            </span>
          </div>
          <div className="cg-text-subtle hidden sm:block">
            {mode === "edit"
              ? "Ctrl+S 写回云盘 · 如需保留原始复杂页眉/批注可使用「另存副本」"
              : "支持直接选中复制文字 · Ctrl+F 全文查找 · 点击左上角「编辑」进入在线编辑"}
          </div>
        </div>
      )}
    </div>
  );
}
