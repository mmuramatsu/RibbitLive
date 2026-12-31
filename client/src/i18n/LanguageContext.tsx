import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import { MESSAGES, type Locale, type Messages } from './messages';

export type { Locale, Messages };

const LANGUAGE_STORAGE_KEY = 'ribbitlive.language';

function detectInitialLocale(): Locale {
  try {
    const saved = window.localStorage.getItem(LANGUAGE_STORAGE_KEY);
    if (saved === 'en' || saved === 'pt-BR') {
      return saved;
    }
  } catch {
    // Ignore storage errors
  }

  if (typeof navigator !== 'undefined') {
    const browserLang = (navigator.language || '').toLowerCase();
    if (browserLang.startsWith('pt')) {
      return 'pt-BR';
    }
  }

  return 'en';
}

let activeLocale: Locale = detectInitialLocale();

export function getActiveMessages(): Messages {
  return MESSAGES[activeLocale];
}

interface LanguageContextValue {
  locale: Locale;
  setLocale: (locale: Locale) => void;
  toggleLocale: () => void;
  t: Messages;
}

const LanguageContext = createContext<LanguageContextValue | null>(null);

export function LanguageProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(() => activeLocale);

  const setLocale = useCallback((next: Locale) => {
    activeLocale = next;
    setLocaleState(next);
    try {
      window.localStorage.setItem(LANGUAGE_STORAGE_KEY, next);
    } catch {
      // Ignore storage errors
    }
  }, []);

  const toggleLocale = useCallback(() => {
    setLocale(locale === 'pt-BR' ? 'en' : 'pt-BR');
  }, [locale, setLocale]);

  useEffect(() => {
    activeLocale = locale;
    document.documentElement.lang = locale;
    document.title = MESSAGES[locale].documentTitle;
  }, [locale]);

  const value = useMemo<LanguageContextValue>(
    () => ({
      locale,
      setLocale,
      toggleLocale,
      t: MESSAGES[locale],
    }),
    [locale, setLocale, toggleLocale],
  );

  return <LanguageContext.Provider value={value}>{children}</LanguageContext.Provider>;
}

export function useI18n(): LanguageContextValue {
  const ctx = useContext(LanguageContext);
  if (!ctx) {
    throw new Error('useI18n must be used within a LanguageProvider');
  }
  return ctx;
}
