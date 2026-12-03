import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { FormattedNumber, IntlProvider } from 'react-intl';
import type { Locale } from '../core/types';
import { directionOf, LOCALES, messagesFor, pickLocale } from '../i18n';
import { cleanOrder } from './serverOrder';
import { cleanNotifyPrefs, type NotifyPrefs } from './notify';
import { cleanVoicePrefs, type VoicePrefs } from './voicePrefs';
import { setUiLanguage } from '../core/ipc';

export type Theme = 'system' | 'light' | 'dark';

export interface Settings {
  locale: Locale;
  theme: Theme;
  /** Interface scale, 0.75–2. */
  uiScale: number;
  /** Message text size in px, 12–24. */
  fontSize: number;
  /** G-01: my order of the servers in the rail, on this computer only. */
  serverOrder?: string[];
  /** G-61: desktop notifications, levels and mutes, on this computer only. */
  notify?: NotifyPrefs;
  /** G-74: voice activity or push to talk, and the keys, on this computer only. */
  voice?: VoicePrefs;
  /** G-64: a short sound when someone joins or leaves my call. On unless false. */
  callSounds?: boolean;
}

export const SCALE_MIN = 0.75;
export const SCALE_MAX = 2;
export const FONT_MIN = 12;
export const FONT_MAX = 24;
const SCALE_STEP = 0.1;
const STORAGE_KEY = 'mvp.settings.v1';

export function defaultSettings(languages: readonly string[] = typeof navigator !== 'undefined' ? navigator.languages : []): Settings {
  // The system language when we have it; otherwise English (owner, 0.4.1).
  return { locale: pickLocale(languages), theme: 'system', uiScale: 1, fontSize: 15 };
}

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

function load(): Settings {
  const base = defaultSettings();
  let stored: Partial<Record<keyof Settings, unknown>> = {};
  try {
    stored = (JSON.parse(localStorage.getItem(STORAGE_KEY) ?? '{}') ?? {}) as Partial<Record<keyof Settings, unknown>>;
  } catch {
    // ignore broken storage
  }
  // URL overrides are for demos and screenshots and are not saved.
  const params = new URLSearchParams(location.search);
  const lang = params.get('lang');
  const theme = params.get('theme');
  // Stored values are checked one by one; anything odd falls back to the default.
  const num = (v: unknown, lo: number, hi: number, d: number) => (typeof v === 'number' && Number.isFinite(v) ? clamp(v, lo, hi) : d);
  return {
    locale: LOCALES.includes(stored.locale as Locale) ? (stored.locale as Locale) : base.locale,
    theme: stored.theme === 'light' || stored.theme === 'dark' || stored.theme === 'system' ? stored.theme : base.theme,
    uiScale: num(stored.uiScale, SCALE_MIN, SCALE_MAX, base.uiScale),
    fontSize: num(stored.fontSize, FONT_MIN, FONT_MAX, base.fontSize),
    serverOrder: cleanOrder(stored.serverOrder),
    notify: cleanNotifyPrefs(stored.notify),
    voice: cleanVoicePrefs(stored.voice),
    ...(stored.callSounds === false ? { callSounds: false } : {}),
    ...(LOCALES.includes(lang as Locale) ? { locale: lang as Locale } : {}),
    ...(theme === 'light' || theme === 'dark' ? { theme } : {}),
  };
}

interface SettingsContextValue {
  settings: Settings;
  update: (patch: Partial<Settings>) => void;
}

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function useSettings(): SettingsContextValue {
  const ctx = useContext(SettingsContext);
  if (!ctx) throw new Error('SettingsProvider missing');
  return ctx;
}

/** Owns the visual settings and applies them to <html>; also wraps IntlProvider. */
export function SettingsProvider({ children, initial }: { children: ReactNode; initial?: Settings }) {
  const [settings, setSettings] = useState<Settings>(() => initial ?? load());
  const [zoomToast, setZoomToast] = useState(false);
  const toastTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const settingsRef = useRef(settings);
  settingsRef.current = settings;

  const update = useCallback((patch: Partial<Settings>) => {
    setSettings((s) => {
      const next = {
        ...s,
        ...patch,
        uiScale: Math.round(clamp(patch.uiScale ?? s.uiScale, SCALE_MIN, SCALE_MAX) * 100) / 100,
        fontSize: clamp(patch.fontSize ?? s.fontSize, FONT_MIN, FONT_MAX),
      };
      try {
        localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
      } catch {
        // private mode etc. – settings still apply for this session
      }
      return next;
    });
  }, []);

  useEffect(() => {
    const root = document.documentElement;
    root.lang = settings.locale;
    // Main's own dialogs (the link prompt) follow the app's language.
    void setUiLanguage(settings.locale);
    document.title = messagesFor(settings.locale)['app.name'];
    root.dir = directionOf(settings.locale);
    root.dataset.theme = settings.theme;
    root.style.fontSize = `${16 * settings.uiScale}px`;
    root.style.setProperty('--msg-font', `${settings.fontSize / 16}rem`);
  }, [settings]);

  // Ctrl+= / Ctrl+- / Ctrl+0 and Ctrl+wheel change the interface scale.
  useEffect(() => {
    const flash = () => {
      setZoomToast(true);
      clearTimeout(toastTimer.current);
      toastTimer.current = setTimeout(() => setZoomToast(false), 1200);
    };
    const step = (dir: number) => {
      update({ uiScale: (settingsRef.current?.uiScale ?? 1) + dir * SCALE_STEP });
      flash();
    };
    const onKey = (e: KeyboardEvent) => {
      if (!(e.ctrlKey || e.metaKey)) return;
      if (e.key === '=' || e.key === '+') step(1);
      else if (e.key === '-') step(-1);
      else if (e.key === '0') {
        update({ uiScale: 1 });
        flash();
      } else return;
      e.preventDefault();
    };
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey) return;
      e.preventDefault();
      step(e.deltaY < 0 ? 1 : -1);
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('wheel', onWheel);
    };
  }, [update]);

  const value = useMemo(() => ({ settings, update }), [settings, update]);

  return (
    <SettingsContext.Provider value={value}>
      <IntlProvider locale={settings.locale} messages={messagesFor(settings.locale)} defaultLocale="he">
        {children}
        {zoomToast && (
          <div className="zoom-toast" role="status">
            <FormattedNumber value={settings.uiScale} style="percent" />
          </div>
        )}
      </IntlProvider>
    </SettingsContext.Provider>
  );
}
