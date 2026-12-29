import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import zhCN from "./locales/zh-CN.json";
import en from "./locales/en.json";

export type SupportedLocale = "zh-CN" | "en";

const STORAGE_KEY = "appkiln.lang";

export function detectInitialLocale(): SupportedLocale {
  if (typeof window !== "undefined") {
    const saved = window.localStorage.getItem(STORAGE_KEY);
    if (saved === "zh-CN" || saved === "en") {
      return saved;
    }
    const navLang = window.navigator.language.toLowerCase();
    if (navLang.startsWith("zh")) {
      return "zh-CN";
    }
    return "en";
  }
  return "zh-CN";
}

export function applyDocumentLang(lang: SupportedLocale): void {
  if (typeof document !== "undefined") {
    document.documentElement.lang = lang;
  }
}

export function persistLocalePreference(lang: SupportedLocale): void {
  if (typeof window !== "undefined") {
    window.localStorage.setItem(STORAGE_KEY, lang);
  }
  applyDocumentLang(lang);
}

const initialLocale = detectInitialLocale();

void i18n.use(initReactI18next).init({
  resources: {
    "zh-CN": { translation: zhCN },
    en: { translation: en },
  },
  lng: initialLocale,
  fallbackLng: "en",
  interpolation: {
    escapeValue: false,
  },
});

applyDocumentLang(initialLocale);

export default i18n;
