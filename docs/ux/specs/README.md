# אפיוני UX

אפיון אחד לכל משימת ממשק מה-backlog (`docs/reviews/po-review-1.md` §8). dev-ui בונה ישירות מהם.

**מה חסר:** רשימת הפערים בממשק, ואפיון של 5 המובילים, ב-[`../GAPS.md`](../GAPS.md).

| קובץ | משימה | אבן דרך |
| --- | --- | --- |
| [B17-mixed-direction.md](B17-mixed-direction.md) | כיוון טקסט מעורב | M1 |
| [B19-recovery-words.md](B19-recovery-words.md) | מסך מילות השחזור | M1 |
| [B11e-edit-profile.md](B11e-edit-profile.md) | עריכת פרופיל | P1 |
| [B18-p2p-states.md](B18-p2p-states.md) | מצבי P2P בממשק | P1 |
| [B11a-d-server-management.md](B11a-d-server-management.md) | עזיבת שרת, עריכה וסגירה, ערוצים, ביטול לינק | P1 |
| [B7-age.md](B7-age.md) | גיל: תיקון תאריך לידה, ערוצי 18+, הודעת איבוד גישה, 120 שנה, UX-15, UX-23 | M2 |
| [B24-about.md](B24-about.md) | מסך "אודות": מסמכים, כתובת דיווח, רישיונות | – |
| [B6-send-states.md](B6-send-states.md) | מצבי שליחה: ממתינה, נשלחה, נמסרה, נכשלה ושליחה חוזרת | M2 |
| [B13-wording.md](B13-wording.md) | ניסוח ושם המוצר: MVS, `mvs://`, ש-1/2/5/8/9, UX-39, UX-40 | M2 |
| [B11-server-settings.md](B11-server-settings.md) | מסך הגדרות השרת המאוחד: כפתור גלוי, כללי, גיל, ערוצים, הזמנה, חשבונות שהורחקו, אזור מסוכן | P1 |
| [B25-context-menus.md](B25-context-menus.md) | תפריטי הקשר: הודעה, ערוץ, חבר, שרת | P1 |
| [voice-rooms.md](voice-rooms.md) | Voice rooms: "Join to create", host hand-off, rename, limit | – |
| [desktop-chrome.md](desktop-chrome.md) | Logo, custom title bar, minimize to the taskbar | – |
| [profile-save.md](profile-save.md) | Profile save: one explicit save, every place updates at once | 0.4.5 |
| [server-icon-description.md](server-icon-description.md) | Server icon and description editing (G-51) | – |
| [server-age-limit.md](server-age-limit.md) | Changing a server's age limit, never silently opening to minors (G-52) | – |
| [update-required.md](update-required.md) | "Update required": local read-only plus an update banner (#577); a call ends at once | – |
| [launch-update-check.md](launch-update-check.md) | Launch update check ("Checking for updates…"), "Can't check for updates" after the 7-day grace, and the feature gates that stop blocking (#700); shots 630–636, 638–639 | – |
| [chat-and-voice-extras.md](chat-and-voice-extras.md) | Typing, reactions, emoji picker, voice settings, deafen, per-person volume, push-to-talk | – |
| [emoji-picker.md](emoji-picker.md) | Full emoji picker: all groups, category tabs, bilingual search (G-27) | – |
| [app-lock.md](app-lock.md) | App lock screens: lock, in-call overlay, loading, settings (G-78) | – |
| [blocked-and-member-search.md](blocked-and-member-search.md) | Blocked accounts list and member search (G-47, G-41) | – |
| [markdown.md](markdown.md) | Markdown in messages: syntax, look, spoilers (G-25) | – |
| [relay-in-app.md](relay-in-app.md) | Relay in the app: relaying status, port mapping and "my address in invite links" consent (#561); shots 530–539 and 620–629 | – |
| [relay-health.md](relay-health.md) | Relay health chip in the chat header: count for staff, state for members (owner question open); shots 610–619 | – |
| [voice-ip-notice.md](voice-ip-notice.md) | קול v1: הודעה חד-פעמית על כתובת ה-IP לפני השיחה הראשונה | – |
| [T21-firewall-tip.md](T21-firewall-tip.md) | טיפ על חומת האש של Windows כשחבר באותה רשת מחובר דרך הממסר (מחכה לדגל `sameLan` בליבה) | – |

**סדר הבנייה:** B11e ו-B18 לא תלויים זה בזה. B11a–d משתמש בעיבוד התמונה של B11e (`app/image.ts`), ושלב התצוגה המקדימה שלו (ש-23) משנה את הסוף של הצטרפות ברקע ב-B18.

## מוסכמות

- **מחרוזות:** כל אפיון כולל טבלה עם מפתח, עברית ואנגלית. dev-ui הוא היחיד שכותב לקבצי ה-JSON. `⁨` ו-`⁩` (FSI/PDI) נכתבים בקובץ בדיוק כך. כלל העטיפה מוגדר ב-B17 §4.
- **ניסוח:** עברית ניטרלית מגדרית. מחליפים רק שמות עצם ממוגדרים ביחיד. "מי ש…" ורבים נשארים. מחרוזות מטבלת המיקרו-קופי של האפיון לא משתנות.
- **שם המוצר:** MVS. לינקים: `mvs://`.
- **קוד זהות (UX-19, הוכרע):** ליד השם בכל הודעה, 0.75rem, `--text-muted`, `aria-hidden`.
- **שינויי חוזה:** כל שינוי ב-`CoreApi` מסומן "שינוי חוזה" בטבלת ה-CoreApi של האפיון.
- **בדיקת קבלה:** כל אפיון מסתיים ברשימת צילומים עם מספר, שם קובץ ומה רואים בהם, ל-`ui/scripts/screenshots.mjs`. טווחי מספרים: B17 70–79, B19 80–89, B11e 90–99, B18 100–109, B11a–d 110–129, B7 130–139, B24 140–149, B6 150–159, B13 160–169, B25 170–179, B11 מאוחד 180–189, B8 (עדכון באפליקציה) 190–199, M1 עם הליבה האמיתית ב-Electron 200–219 (`ui/scripts/real-core-shots.mjs`), T8-01 (הליבה לא זמינה) 220–229, סוג החיבור (ישיר / ממסר) 230–239, שיחות קוליות 240–249, ניהול השרת (שינוי שם, עזיבה, סגירה) 250–259, טיפ חומת האש (T21) 260–269, מתג "ממסר בלבד" 270–279, הודעות שממתינות למפתח הערוץ (#288) 280–289, שחזור חשבון 290–299, יציאה מהחשבון במחשב הזה (#304) 300–309, תיקון תאריך לידה ממתין (B7, #306) 310–319, סידור השרתים (G-01) 320–329: תג האזכורים והחלונית עם שם השרת בפס (G-05, G-06) 323, סדר הערוצים (G-11) 330–339, הודעות חדשות וקפיצה (G-21) 340–349, השתקה וסימון הכול כנקרא (G-03, G-04, G-17) 350–359, התראות (#336) 360–369, אזכורים (G-24) 370–379, חדרי קול (voice-rooms) 380–389, מסגרת החלון והלוגו (desktop-chrome) 390–399, שמירת הפרופיל (profile-save) 400–409, ממסר לחברי השרתים (member-relays) 410–419, חיבור ממכשיר אחר (device-link) 420–429, הודעה על מכשיר שנוסף (device-notice) 430–439, שיחה 0.5.0 (מפריד תאריך G-23, קפיצה לאחרונה G-33, ↑ לעריכה G-32) 440–449: מפריד התאריך 448, וצ'אט וקול – תוספות (chat-and-voice-extras) 440–447, בורר אימוג'י מלא (emoji-picker, G-27) 450–459, נעילת האפליקציה (app-lock, G-78) 460–469, חשבונות חסומים וחיפוש חברים (blocked-and-member-search, G-47, G-41) 470–479, Markdown בהודעות (markdown, G-25) 480–489, קישור להודעה (G-30, docs/design/g30-message-links.md) 490–499, נושא הערוץ (G-14, docs/design/channel-topic.md) 500–509, "בית" אחרי הרשמה ושדה הדבקה (G-92) 510–519, הודעות שאי אפשר לפתוח (core #527) 520–529, ממסר באפליקציה – מסכי הסכמה (relay-in-app) 530–539.
- **טווחים נוספים (2026-11-25):** סמל ותיאור השרת (server-icon-description, G-51) 540–549, הגבלת הגיל של שרת (server-age-limit, G-52) 550–559, "צריך לעדכן" (update-required) 560–569, דיווחים (G-48) 600–609.
