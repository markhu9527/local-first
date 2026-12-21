import { ArrowLeftIcon } from "@phosphor-icons/react/ArrowLeft";
import { CheckCircleIcon } from "@phosphor-icons/react/CheckCircle";
import { MoonIcon } from "@phosphor-icons/react/Moon";
import { SunIcon } from "@phosphor-icons/react/Sun";
import { TranslateIcon } from "@phosphor-icons/react/Translate";
import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { changeLanguage } from "@/i18n";
import "./settings-page.css";

const themes = [
  { value: "light", Icon: SunIcon },
  { value: "dark", Icon: MoonIcon },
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
  const { t, i18n } = useTranslation();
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
          aria-label={t("settings.back")}
          title={t("settings.back")}
          onClick={onBack}
        >
          <ArrowLeftIcon />
        </button>
        <h1 id="settings-title">{t("settings.title")}</h1>
      </header>
      <fieldset>
        <legend>{t("settings.theme")}</legend>
        <div className="theme-options">
          {themes.map(({ value, Icon }) => (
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
                  {t(`settings.${value}`)}
                  {theme === value && <CheckCircleIcon weight="fill" size={18} />}
                </span>
              </span>
            </label>
          ))}
        </div>
      </fieldset>
      <div className="language-setting">
        <TranslateIcon size={20} />
        <label htmlFor="language">{t("settings.language")}</label>
        <select
          id="language"
          value={i18n.language}
          onChange={(event) => changeLanguage(event.currentTarget.value)}
        >
          <option lang="zh-CN" value="zh-CN">
            简体中文
          </option>
          <option lang="en" value="en">
            English
          </option>
        </select>
      </div>
    </section>
  );
}
