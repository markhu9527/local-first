import { GearSixIcon } from "@phosphor-icons/react/GearSix";
import { IconContext } from "@phosphor-icons/react/dist/lib/context";
import { invoke, isTauri } from "@tauri-apps/api/core";
import {
  type CSSProperties,
  StrictMode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createRoot } from "react-dom/client";
import { useTranslation } from "react-i18next";
import "@/i18n";
import logo from "@/assets/logo.svg";
import { DeviceList } from "@/device-list";
import type { DeviceInfo } from "@/discovery";
import { uiError, type UiError } from "@/i18n/errors";
import { createPanelProgress } from "@/panel-progress";
import { createPeerProgress } from "@/peer-progress";
import { ReceiveDialog, useReceives } from "@/receive-dialog";
import { SettingsPage, type Theme } from "@/settings-page";
import { TextEditor } from "@/text-dialog";
import { applyPrefill, type Draft } from "@/text-flow";
import { readClipboard, sendText, type TransferRecord, useTransfers } from "@/transfer";
import { TransferPanel } from "@/transfer-panel";
import { WindowControls } from "@/window-controls";
import "./index.css";

const isDesktop = isTauri();
const isWindows = isDesktop && import.meta.env.IS_WINDOWS;
const noRecords: readonly TransferRecord[] = [];

type WindowsLayout = { revision: number } & (
  | { mode: "pending" | "custom" }
  | { mode: "dwm"; right: number; top: number }
);

function useTitlebar(theme: Theme) {
  const [layout, setLayout] = useState<WindowsLayout>({ mode: "pending", revision: -1 });
  useEffect(() => {
    if (!isWindows) return;
    let active = true;
    function apply(next: WindowsLayout) {
      if (active) setLayout((prev) => (next.revision > prev.revision ? next : prev));
    }
    function onChange(event: Event) {
      apply((event as CustomEvent<WindowsLayout>).detail);
    }
    window.addEventListener("titlebar-changed", onChange);
    // 先订阅再读取，跳过 StrictMode 首次挂载后立即清理的那次请求。
    queueMicrotask(() => {
      if (active) {
        invoke<WindowsLayout>("titlebar_layout", { theme })
          .then(apply)
          .catch((error) => console.error("读取 Windows 标题栏布局失败", error));
      }
    });
    return () => {
      active = false;
      window.removeEventListener("titlebar-changed", onChange);
    };
  }, [theme]);

  if (isWindows) return layout;
  if (!isDesktop) return { mode: "browser" } as const;
  return { mode: import.meta.env.IS_MACOS ? "macos" : "custom" } as const;
}

type EditSession = Draft & { error?: UiError; busy?: boolean };

function useTextEditor() {
  const token = useRef(0);
  const active = useRef<EditSession>(undefined);
  const [draft, setDraft] = useState<EditSession>();

  // 事件与 IPC 回调同步检查本次会话。迟到的正文不能被 React 的待执行更新闭包持有。
  const update = useCallback((next?: EditSession) => {
    active.current = next;
    setDraft(next);
  }, []);

  const open = useCallback(
    (peer: DeviceInfo) => {
      const id = ++token.current;
      update({ token: id, peer, text: "", dirty: false, selection: [0, 0] });
      void readClipboard().then(
        (text) => {
          const next = applyPrefill(active.current, id, text);
          if (next !== active.current) update(next);
        },
        (cause) => {
          const current = active.current;
          if (current?.token === id && !current.dirty)
            update({ ...current, error: uiError(cause) });
        },
      );
    },
    [update],
  );

  const suspend = useCallback(
    (id: number, selection: Draft["selection"]) => {
      const current = active.current;
      if (current?.token === id) update({ ...current, selection });
    },
    [update],
  );

  function edit(text: string) {
    const current = active.current;
    if (!current || current.busy) return;
    update({ ...current, text, dirty: true, error: undefined });
  }

  function release(id: number) {
    const current = active.current;
    if (current?.token !== id) return;
    // 收件插队时选区可能已更新，清除 React 保留的最后一份草稿正文。
    current.text = "";
    update(undefined);
  }

  async function submit() {
    const current = active.current;
    if (!current || current.busy) return;
    update({ ...current, busy: true, error: undefined });
    try {
      await sendText(current.peer.deviceId, current.text);
      release(current.token);
    } catch (cause) {
      if (active.current?.token === current.token)
        update({ ...active.current, busy: false, error: uiError(cause) });
    }
  }

  function cancel() {
    const current = active.current;
    if (current && !current.busy) release(current.token);
  }

  return { draft, open, suspend, edit, submit, cancel };
}

function App() {
  const { t } = useTranslation();
  const [theme, setTheme] = useState<Theme>("light");
  const titlebar = useTitlebar(theme);
  const insets =
    titlebar.mode === "dwm"
      ? { "--frame-top": `${titlebar.top}px`, "--caption-width": `${titlebar.right}px` }
      : undefined;
  const [settingsOpen, setSettingsOpen] = useState(false);
  const settingsButton = useRef<HTMLButtonElement>(null);
  const [progress] = useState(createPeerProgress);
  const [panel] = useState(createPanelProgress);
  const records = useTransfers(progress, panel)?.records ?? noRecords;
  const inbox = useReceives(records);
  const editor = useTextEditor();
  const receiving = !!(inbox.receipt || inbox.head);
  const blocked = receiving || !!editor.draft;
  const lastFocus = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    // 收件时工具栏可能先被禁用，showModal 因而无法记住原焦点。
    if (blocked || !lastFocus.current || document.activeElement !== document.body) return;
    lastFocus.current.focus();
    if (document.activeElement === document.body) {
      document
        .querySelector<HTMLElement>(
          ".settings-page header button, .workbench:not([hidden]) .sidebar-toggle",
        )
        ?.focus();
    }
  }, [blocked]);

  const closeSettings = useCallback(() => {
    setSettingsOpen(false);
    settingsButton.current?.focus();
  }, []);

  return (
    <main
      className="app"
      data-theme={theme}
      style={insets as CSSProperties}
      onFocusCapture={(event) => {
        if (!blocked && !event.target.closest("dialog")) lastFocus.current = event.target;
      }}
    >
      <header className="titlebar" data-tauri-drag-region="deep" data-controls={titlebar.mode}>
        <div className="brand">
          <img src={logo} alt="" width="24" height="24" draggable={false} />
          <span>Local First</span>
        </div>
        <TransferPanel records={records} progress={panel} blocked={blocked} />
        <button
          ref={settingsButton}
          className="settings-button icon-button"
          type="button"
          aria-label={t("settings.title")}
          title={t("settings.title")}
          aria-pressed={settingsOpen}
          disabled={blocked}
          data-tauri-drag-region="false"
          onClick={() => setSettingsOpen(!settingsOpen)}
        >
          <GearSixIcon />
        </button>
        {titlebar.mode === "custom" && <WindowControls />}
      </header>
      <DeviceList
        hidden={settingsOpen}
        blocked={blocked}
        onEdit={editor.open}
        records={records}
        progress={progress}
      />
      {settingsOpen && (
        <SettingsPage theme={theme} onThemeChange={setTheme} onBack={closeSettings} />
      )}
      {receiving ? (
        <ReceiveDialog {...inbox} />
      ) : editor.draft ? (
        <TextEditor
          key={editor.draft.token}
          draft={editor.draft}
          error={editor.draft.error}
          busy={!!editor.draft.busy}
          onEdit={editor.edit}
          onSuspend={editor.suspend}
          onSubmit={editor.submit}
          onCancel={editor.cancel}
          notice={inbox.toast}
        />
      ) : (
        inbox.toast
      )}
    </main>
  );
}

const root = document.getElementById("root");
if (!root) {
  throw new Error("未找到应用挂载节点");
}

createRoot(root).render(
  <StrictMode>
    <IconContext value={{ size: 16, weight: "regular", "aria-hidden": true }}>
      <App />
    </IconContext>
  </StrictMode>,
);
