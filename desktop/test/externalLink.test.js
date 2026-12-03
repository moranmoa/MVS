'use strict';
// The link prompt (openExternal) in the app's language: externalLink.js, and
// main.js / preload.js wiring it to the renderer's report (ui:language).
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const { TEXT, uiLanguage, languageFor, confirmOptions } = require('../src/externalLink');

const HREF = 'https://xn--80ak6aa92e.com/';

test('Hebrew: the prompt, Open and Cancel in Hebrew; Cancel is the default; the link as parsed', () => {
  const o = confirmOptions('he', HREF);
  assert.equal(o.message, 'לפתוח את הקישור בדפדפן?\u200f');
  assert.deepEqual(o.buttons, ['פתיחה', 'ביטול']);
  assert.equal(o.defaultId, 1);
  assert.equal(o.cancelId, 1);
  assert.equal(o.detail, HREF);
  assert.equal(o.type, 'question');
});

test('English: the prompt, Open and Cancel in English; Cancel is the default', () => {
  const o = confirmOptions('en', HREF);
  assert.equal(o.message, 'Open this link in your browser?');
  assert.deepEqual(o.buttons, ['Open', 'Cancel']);
  assert.equal(o.defaultId, 1);
  assert.equal(o.cancelId, 1);
  assert.equal(o.detail, HREF);
});

test("an unknown language falls back to English; both sets have the same keys", () => {
  assert.deepEqual(confirmOptions('fr', HREF).buttons, ['Open', 'Cancel']);
  assert.deepEqual(Object.keys(TEXT.he).sort(), Object.keys(TEXT.en).sort());
});

test("the renderer's report is 'he' or 'en' only", () => {
  assert.equal(uiLanguage('he'), 'he');
  assert.equal(uiLanguage('en'), 'en');
  for (const bad of ['HE', 'he-IL', 'fr', '', null, undefined, 1, {}, ['he']]) assert.equal(uiLanguage(bad), null, String(bad));
});

test("the dialog follows the app's language; before any report, the system's (else English)", () => {
  assert.equal(languageFor('en', 'he-IL'), 'en');
  assert.equal(languageFor('he', 'en-US'), 'he');
  assert.equal(languageFor(null, 'he-IL'), 'he');
  assert.equal(languageFor(null, 'he'), 'he');
  assert.equal(languageFor(null, 'iw'), 'he');
  assert.equal(languageFor(null, 'en-GB'), 'en');
  assert.equal(languageFor(null, 'fr-FR'), 'en');
  assert.equal(languageFor(null, ''), 'en');
  assert.equal(languageFor(null, undefined), 'en');
});

test('main.js uses it for the link prompt, and takes ui:language only from our own page', () => {
  const main = fs.readFileSync(path.join(__dirname, '..', 'src', 'main.js'), 'utf8');
  assert.match(main, /dialog\.showMessageBox\(win, externalLink\.confirmOptions\(lang, new URL\(url\)\.href\)\)/);
  assert.match(main, /externalLink\.languageFor\(uiLanguage, app\.getLocale\(\)\)/);
  assert.doesNotMatch(main, /'Open this link in your browser\?'/);
  const handler = main.slice(main.indexOf("ipcMain.handle('ui:language'"), main.indexOf("ipcMain.handle('badge:set'"));
  assert.match(handler, /if \(!fromUs\(event\)\) return false;/);
  assert.match(handler, /externalLink\.uiLanguage\(lang\)/);
  const preload = fs.readFileSync(path.join(__dirname, '..', 'src', 'preload.js'), 'utf8');
  assert.match(preload, /setUiLanguage: \(lang\) => ipcRenderer\.invoke\('ui:language', String\(lang\)\)/);
});
