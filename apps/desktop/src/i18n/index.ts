import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { en } from "./locales/en";
import { zhCN } from "./locales/zh-CN";

const languageKey = "local-first.language";
const resources = { "zh-CN": { translation: zhCN }, en: { translation: en } };

function initialLanguage() {
  try {
    return localStorage.getItem(languageKey) === "en" ? "en" : "zh-CN";
  } catch {
    return "zh-CN";
  }
}

const language = initialLanguage();
void i18n.use(initReactI18next).init({
  lng: language,
  fallbackLng: "zh-CN",
  supportedLngs: Object.keys(resources),
  load: "currentOnly",
  resources,
  initAsync: false,
  interpolation: { escapeValue: false },
});
document.documentElement.lang = language;

export function changeLanguage(language: string) {
  if (language !== "zh-CN" && language !== "en") return;
  void i18n.changeLanguage(language);
  document.documentElement.lang = language;
  try {
    localStorage.setItem(languageKey, language);
  } catch {
    // 本地存储不可用时，仍允许在本次运行中切换。
  }
}
