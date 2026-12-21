import { ArrowLeftIcon } from "@phosphor-icons/react/ArrowLeft";
import { CheckCircleIcon } from "@phosphor-icons/react/CheckCircle";
import { MoonIcon } from "@phosphor-icons/react/Moon";
import { SunIcon } from "@phosphor-icons/react/Sun";
import { TranslateIcon } from "@phosphor-icons/react/Translate";
import { useEffect, useRef } from "react";
import "./settings-page.css";

const themes = [
  { value: "light", label: "浅色", Icon: SunIcon },
  { value: "dark", label: "深色", Icon: MoonIcon },
] as const;

export type Theme = (typeof themes)[number]["value"];

function ThemePreview({ theme }: { theme: Theme }) {
  return (
    <svg className="theme-preview" data-theme={theme} viewBox="0 0 180 84" aria-hidden="true">
      <rect width="180" height="84" fill="var(--window)" />
      <rect width="50" height="84" fill="var(--sidebar)" />
      <path d="M50 0v84" stroke="var(--line)" />
      <rect x="8" y="12" width="20" height="4" rx="2" fill="var(--muted)" />
      <rect x="6" y="24" width="38" height="12" rx="3" fill="var(--selected)" />
      <path d="M12 30h20" stroke="var(--accent-ink)" strokeWidth="3" strokeLinecap="round" />
      <path d="M12 45h24 M12 60h16" stroke="var(--line)" strokeWidth="3" strokeLinecap="round" />
      <g fill="none" stroke="var(--ring)">
        <circle cx="115" cy="42" r="32" />
        <circle cx="115" cy="42" r="23" />
        <circle cx="115" cy="42" r="14" />
      </g>
      <rect x="108" y="35" width="14" height="14" rx="4" fill="var(--accent)" />
    </svg>
  );
}

export function SettingsPage({
  theme,
  onThemeChange,
  onBack,
}: {
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  onBack: () => void;
}) {
  const backButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    backButton.current?.focus();
    function handleEscape(event: KeyboardEvent) {
      if (event.key === "Escape" && !document.querySelector("dialog[open]")) onBack();
    }
    document.addEventListener("keydown", handleEscape);
    return () => document.removeEventListener("keydown", handleEscape);
  }, [onBack]);

  return (
    <section className="settings-page" aria-labelledby="settings-title">
      <header>
        <button
          ref={backButton}
          className="icon-button"
          type="button"
          aria-label="返回"
          title="返回"
          onClick={onBack}
        >
          <ArrowLeftIcon />
        </button>
        <h1 id="settings-title">设置</h1>
      </header>
      <fieldset>
        <legend>主题</legend>
        <div className="theme-options">
          {themes.map(({ value, label, Icon }) => (
            <label key={value}>
              <input
                className="sr-only"
                type="radio"
                name="theme"
                value={value}
                checked={theme === value}
                onChange={() => onThemeChange(value)}
              />
              <span className="theme-card">
                <ThemePreview theme={value} />
                <span className="theme-label">
                  <Icon />
                  {label}
                  {theme === value && <CheckCircleIcon weight="fill" size={18} />}
                </span>
              </span>
            </label>
          ))}
        </div>
      </fieldset>
      <div className="language-setting">
        <TranslateIcon size={20} />
        <div>
          <label htmlFor="language">语言</label>
          <p id="language-hint">暂不支持切换</p>
        </div>
        <select id="language" disabled aria-describedby="language-hint">
          <option value="zh-CN">简体中文</option>
        </select>
      </div>
    </section>
  );
}
