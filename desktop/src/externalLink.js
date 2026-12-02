'use strict';
// The "open this link in your browser?" prompt (openExternal in main.js), in
// the app's language. Main has no catalogue, so the two strings sets live here.
// The renderer reports its language (ui:language); until it does, the system
// language decides, as the renderer's own default does ("system, else English").

const TEXT = {
  he: { open: 'פתיחה', cancel: 'ביטול', message: 'לפתוח את הקישור בדפדפן?\u200f' },
  en: { open: 'Open', cancel: 'Cancel', message: 'Open this link in your browser?' },
};

/** The renderer's report, checked: 'he' or 'en' only; anything else is ignored (null). */
function uiLanguage(value) {
  return value === 'he' || value === 'en' ? value : null;
}

/** The dialog's language: the app's, else the system's (Hebrew, incl. the old "iw" tag), else English. */
function languageFor(reported, systemLocale) {
  if (reported) return reported;
  const base = String(systemLocale || '').toLowerCase().split('-')[0];
  return base === 'he' || base === 'iw' ? 'he' : 'en';
}

/**
 * The showMessageBox options. `href` is the parsed URL (punycode, so look-alike
 * hosts are visible), shown as is in both languages. Cancel is the default.
 */
function confirmOptions(lang, href) {
  const t = TEXT[lang] || TEXT.en;
  return {
    type: 'question',
    buttons: [t.open, t.cancel],
    defaultId: 1,
    cancelId: 1,
    noLink: true,
    message: t.message,
    detail: href,
  };
}

module.exports = { TEXT, uiLanguage, languageFor, confirmOptions };
