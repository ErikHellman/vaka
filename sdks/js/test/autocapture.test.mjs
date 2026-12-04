import { test, beforeEach, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { buildSync } from 'esbuild';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// Bundle the module on its own: the SDK entry reads `window` at load time, and Node has none.
const out = join(mkdtempSync(join(tmpdir(), 'vaka-ac-')), 'autocapture.mjs');
buildSync({ entryPoints: [new URL('../src/autocapture.ts', import.meta.url).pathname], bundle: true, format: 'esm', outfile: out, logLevel: 'silent' });
const { installAutocapture, selectorFor } = await import(out);

// A tiny DOM: enough for closest/getAttribute/parentElement and event dispatch.
class El {
  constructor(tag, attrs = {}, children = [], text = '') {
    this.tagName = tag.toUpperCase();
    this.attrs = { ...attrs };
    this.id = attrs.id || '';
    this.className = attrs.class || '';
    this.children = children;
    this.parentElement = null;
    this._text = text;
    for (const c of children) c.parentElement = this;
    if (tag === 'a') this.href = attrs.href ? new URL(attrs.href, location.href).href : '';
    if (tag === 'a') this.target = attrs.target || '';
    this.type = attrs.type || '';
    this.disabled = 'disabled' in attrs;
    this.value = attrs.value || '';
  }
  get textContent() {
    return this._text + this.children.map((c) => c.textContent).join('');
  }
  getAttribute(k) {
    return k in this.attrs ? this.attrs[k] : null;
  }
  hasAttribute(k) {
    return k in this.attrs;
  }
  matches(sel) {
    return sel.split(',').some((s) => matchOne(this, s.trim()));
  }
  closest(sel) {
    for (let e = this; e; e = e.parentElement) if (e.matches(sel)) return e;
    return null;
  }
  querySelector(sel) {
    for (const c of this.children) {
      if (c.matches(sel)) return c;
      const d = c.querySelector(sel);
      if (d) return d;
    }
    return null;
  }
  get form() {
    return this.closest('form');
  }
  get elements() {
    const all = [];
    const walk = (e) => e.children.forEach((c) => (all.push(c), walk(c)));
    walk(this);
    return all;
  }
}

function matchOne(el, s) {
  const m = s.match(/^([a-z]*)(?:\[([\w-]+)(?:="([^"]*)")?\])?$/);
  if (!m) return false;
  const [, tag, attr, val] = m;
  if (tag && el.tagName.toLowerCase() !== tag) return false;
  if (attr && !(attr in el.attrs)) return false;
  if (attr && val !== undefined && el.attrs[attr] !== val) return false;
  return !!(tag || attr);
}

class Target {
  constructor() {
    this.l = {};
  }
  addEventListener(t, f) {
    (this.l[t] ||= []).push(f);
  }
  removeEventListener(t, f) {
    this.l[t] = (this.l[t] || []).filter((x) => x !== f);
  }
  fire(t, ev) {
    for (const f of this.l[t] || []) f(ev);
  }
}

let sent;
let stop;
let observers;

beforeEach(() => {
  sent = [];
  observers = [];
  globalThis.location = { href: 'https://shop.example.com/cart', host: 'shop.example.com' };
  globalThis.window = new Target();
  globalThis.document = Object.assign(new Target(), { documentElement: {}, visibilityState: 'visible' });
  globalThis.MutationObserver = class {
    constructor(cb) {
      this.cb = cb;
      observers.push(this);
    }
    observe() {}
    disconnect() {}
  };
});

afterEach(() => stop && stop());

const start = (o = {}) => (stop = installAutocapture({ deadClickTimeoutMs: 20, ...o }, (name, props) => sent.push({ name, props })));
const click = (target, x = 10, y = 10) => document.fire('click', { target, clientX: x, clientY: y });
const wait = (ms) => new Promise((r) => setTimeout(r, ms));

test('selectors prefer data-vaka-name and ids and skip generated classes', () => {
  const btn = new El('button', { class: 'btn primary css-1x2y3z' });
  new El('div', { id: 'checkout' }, [new El('form', {}, [btn])]);
  assert.equal(selectorFor(btn), 'div#checkout > form > button.btn.primary');
  const named = new El('span', {}, [], 'x');
  new El('div', { 'data-vaka-name': 'pay' }, [named]);
  assert.equal(selectorFor(named), '[data-vaka-name="pay"] > span');
});

test('three quick clicks on one spot send one rage click', () => {
  start({ deadClicks: false });
  const btn = new El('button', { class: 'apply' }, [], 'Apply coupon');
  click(btn);
  click(btn, 12, 11);
  click(btn, 14, 9);
  click(btn, 13, 10);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].name, '$rage_click');
  assert.equal(sent[0].props.selector, 'button.apply');
  assert.equal(sent[0].props.text, 'Apply coupon');
  // Clicks far apart are not rage.
  sent = [];
  stop();
  start({ deadClicks: false });
  click(btn, 0, 0);
  click(btn, 200, 0);
  click(btn, 400, 0);
  assert.equal(sent.length, 0);
});

test('a click with no reaction is a dead click; a DOM change cancels it', async () => {
  start({ rageClicks: false });
  const dead = new El('button', { type: 'button' }, [], 'Export');
  click(dead);
  click(dead); // a second click while one check is pending reports once
  await wait(40);
  assert.deepEqual(sent.map((s) => s.name), ['$dead_click']);
  assert.equal(sent[0].props.text, 'Export');

  sent = [];
  const live = new El('button', { type: 'button' }, [], 'Open menu');
  click(live);
  await wait(1);
  observers[0].cb([]);
  await wait(40);
  assert.equal(sent.length, 0);

  // Plain text and disabled buttons are not candidates.
  click(new El('p', {}, [], 'hello'));
  click(new El('button', { disabled: '' }, [], 'Pay'));
  await wait(40);
  assert.equal(sent.length, 0);
});

test('outbound links and downloads strip query strings', () => {
  start({ deadClicks: false, rageClicks: false });
  click(new El('a', { href: 'https://docs.other.org/guide?token=secret#top' }, [], 'Docs'));
  click(new El('a', { href: '/files/report.pdf?sig=abc' }, [], 'Report'));
  click(new El('a', { href: '/export', download: 'data.csv' }, [], 'Export'));
  click(new El('a', { href: '/pricing' }, [], 'Pricing'));
  assert.deepEqual(sent.map((s) => s.name), ['$outbound', '$download', '$download']);
  assert.equal(sent[0].props.href, 'https://docs.other.org/guide');
  assert.equal(sent[0].props.host, 'docs.other.org');
  assert.equal(sent[1].props.file, 'report.pdf');
  assert.equal(sent[1].props.extension, 'pdf');
  assert.equal(sent[1].props.href, 'https://shop.example.com/files/report.pdf');
  assert.equal(sent[2].props.file, 'data.csv');
});

test('form submits send the form shape, never values or input text', () => {
  start();
  const email = new El('input', { type: 'email', value: 'a@b.se' });
  const form = new El('form', { id: 'signup', method: 'POST', action: '/api/signup?x=1' }, [email, new El('input', { type: 'hidden', value: 't' }), new El('textarea', {}, [], 'secret note'), new El('button', { type: 'submit' }, [], 'Go')]);
  document.fire('submit', { target: form });
  assert.equal(sent.length, 1);
  assert.equal(sent[0].name, '$form_submit');
  assert.deepEqual(sent[0].props, { selector: 'form#signup', tag: 'form', method: 'post', form: 'signup', action: '/api/signup', fields: 2 });
  assert.ok(!JSON.stringify(sent).includes('a@b.se'));
  assert.ok(!JSON.stringify(sent).includes('secret'));
});

test('elements that hold form fields, masked or no-capture elements send no text or nothing', async () => {
  start({ deadClicks: false });
  const label = new El('button', { class: 'wrap' }, [new El('input', { type: 'text', value: 'typed' })], 'Search');
  click(label);
  click(label);
  click(label);
  assert.equal(sent[0].props.text, undefined);
  sent = [];
  const masked = new El('div', { 'data-vaka-mask': '' }, [new El('a', { href: 'https://x.org/a' }, [], 'Erik Hellman')]);
  click(masked.children[0]);
  assert.equal(sent[0].props.text, undefined);
  sent = [];
  const off = new El('div', { 'data-vaka-no-capture': '' }, [new El('a', { href: 'https://x.org/a' }, [], 'x')]);
  click(off.children[0]);
  assert.equal(sent.length, 0);
});

test('single signals can be turned off', () => {
  start({ outboundLinks: false, downloads: false, formSubmits: false, deadClicks: false });
  click(new El('a', { href: 'https://other.org/' }));
  click(new El('a', { href: '/a.zip' }));
  document.fire('submit', { target: new El('form') });
  assert.equal(sent.length, 0);
});
