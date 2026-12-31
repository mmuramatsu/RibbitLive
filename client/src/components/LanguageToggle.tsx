import { useI18n } from '../i18n/LanguageContext';

export function LanguageToggle() {
  const { locale, toggleLocale, t } = useI18n();
  const isPt = locale === 'pt-BR';
  const title = isPt ? t.languageToggle.switchToEn : t.languageToggle.switchToPtBr;

  return (
    <button
      type="button"
      className="language-toggle-btn"
      onClick={toggleLocale}
      title={title}
      aria-label={title}
    >
      <svg
        className="language-toggle-icon"
        width="16"
        height="16"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
      >
        <circle cx="12" cy="12" r="10" />
        <path d="M2 12h20" />
        <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
      </svg>
      <span className={isPt ? 'language-toggle-option is-active' : 'language-toggle-option'}>
        PT-BR
      </span>
      <span className="language-toggle-sep" aria-hidden="true">
        /
      </span>
      <span className={!isPt ? 'language-toggle-option is-active' : 'language-toggle-option'}>
        EN
      </span>
    </button>
  );
}
