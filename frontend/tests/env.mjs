/* ==========================================================================
   A browser, minus the browser.
   --------------------------------------------------------------------------
   The frontend is three plain scripts with no build step and no type checker,
   and until now nothing executed them: every check about them was a grep over
   the source. That catches a renamed field and nothing else — it cannot tell
   whether the catalogue asks for page 2, whether a failed request leaves the
   "load more" flag stuck, or whether the escaping helper escapes.

   So the scripts are run here, for real, against a DOM small enough to read in
   one sitting. It is not a browser: there is no layout, no CSS, no real event
   dispatch. What it does provide is everything the three scripts actually
   touch — element construction, attributes, class lists, children,
   `querySelector` by id, timers, storage, history, and a `fetch` that answers
   from a table the test writes.

   The scripts are evaluated with `new Function` rather than `node:vm` on
   purpose: a function body runs in this realm, so the arrays, objects and
   promises the frontend builds are the very same ones a test can assert on.
   Inside a `vm` context they would belong to a second realm, where
   `assert.deepStrictEqual` fails on the prototype alone.

   The rule that keeps this honest: `querySelector` never returns null, so a
   script reaching for an element the page does not declare gets a placeholder
   instead of throwing. A missing element is therefore invisible here — which is
   acceptable, because that class of mistake is about the real HTML and is
   checked from Rust in `src/guard.rs`, which reads `index.html` and
   `anime.html` directly. What is checked here is behaviour, and behaviour is
   what a placeholder cannot fake.
   ========================================================================== */

import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, '..');

export function readFrontend(name) {
    return readFileSync(join(ROOT, name), 'utf8');
}

/** Lets every already-resolved promise chain finish. */
export function settle(rounds = 80) {
    let chain = Promise.resolve();
    for (let i = 0; i < rounds; i += 1) {
        chain = chain.then(() => new Promise((r) => setImmediate(r)));
    }
    return chain;
}

// --------------------------------------------------------------- elements

function classListOf(el) {
    const read = () => String(el.className || '').split(/\s+/).filter(Boolean);
    return {
        add(...names) {
            const list = read();
            for (const n of names) if (!list.includes(n)) list.push(n);
            el.className = list.join(' ');
        },
        remove(...names) {
            el.className = read().filter((c) => !names.includes(c)).join(' ');
        },
        contains(name) {
            return read().includes(name);
        },
        toggle(name, force) {
            const want = force === undefined ? !read().includes(name) : !!force;
            if (want) this.add(name);
            else this.remove(name);
            return want;
        },
    };
}

class Text {
    constructor(value) {
        this.nodeValue = String(value);
        this.parentNode = null;
    }
    get textContent() {
        return this.nodeValue;
    }
}

/**
 * The subset of CSS selectors the scripts use: `#id`, `.class`, `tag`, and the
 * `[data-media]` attribute selectors the media tabs use.
 */
function matches(el, selector) {
    const s = String(selector).trim();
    if (s.startsWith('[')) {
        const m = /^\[\s*([\w-]+)\s*(?:=\s*"([^"]*)")?\s*\]$/.exec(s);
        if (!m) return false;
        const name = m[1];
        if (!Object.prototype.hasOwnProperty.call(el.attributes, name)) return false;
        return m[2] === undefined ? true : el.attributes[name] === m[2];
    }
    if (s.startsWith('#')) return el.id === s.slice(1);
    if (s.startsWith('.')) {
        return String(el.className || '').split(/\s+/).includes(s.slice(1));
    }
    return el.tagName === s.toUpperCase();
}

/** Exported so a test can build one without going through `document`. */
export class El {
    constructor(tag) {
        this.tagName = String(tag || 'div').toUpperCase();
        this.attributes = Object.create(null);
        this.childNodes = [];
        this.parentNode = null;
        this.dataset = Object.create(null);
        this.style = Object.create(null);
        this.className = '';
        this.classList = classListOf(this);
        this.hidden = false;
        this._value = '';
        this.checked = false;
        this.disabled = false;
        this.type = '';
        this.id = '';
        this.placeholder = false;
        this._html = '';
        this._listeners = Object.create(null);
        this._bySelector = new Map();
    }

    /**
     * `input.value` is always a string, even when a number was assigned to it —
     * and the library dialog assigns the score straight out of the JSON, so
     * without the coercion the payload it posts would carry a bare number.
     */
    get value() {
        return this._value;
    }
    set value(v) {
        this._value = v === null || v === undefined ? '' : String(v);
    }

    // --- attributes -------------------------------------------------

    setAttribute(name, value) {
        const key = String(name);
        this.attributes[key] = String(value);
        if (key === 'id') this.id = String(value);
        if (key === 'class') this.className = String(value);
        if (key === 'value') this.value = value;
        if (key === 'type') this.type = String(value);
        if (key.startsWith('data-')) {
            // `data-i18n-ph` reads back as `dataset.i18nPh`, the one
            // transformation that matters to the scripts.
            const camel = key.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
            this.dataset[camel] = String(value);
        }
    }

    /** `img.src = …` and `getAttribute('src')` are the same attribute. */
    get src() {
        return this.getAttribute('src') || '';
    }
    set src(value) {
        this.setAttribute('src', value);
    }

    get href() {
        return this.getAttribute('href') || '';
    }
    set href(value) {
        this.setAttribute('href', value);
    }

    getAttribute(name) {
        const key = String(name);
        return Object.prototype.hasOwnProperty.call(this.attributes, key) ? this.attributes[key] : null;
    }

    removeAttribute(name) {
        delete this.attributes[String(name)];
        if (String(name) === 'id') this.id = '';
    }

    hasAttribute(name) {
        return Object.prototype.hasOwnProperty.call(this.attributes, String(name));
    }

    // --- content ----------------------------------------------------

    get textContent() {
        if (this.childNodes.length === 0) return this._text || '';
        return this.childNodes.map((c) => (c instanceof El ? c.textContent : c.nodeValue)).join('');
    }

    /** The text assigned directly, with no children of its own. */
    get ownText() {
        return this._text || '';
    }

    set textContent(value) {
        this.childNodes = [];
        this._text = value === null || value === undefined ? '' : String(value);
    }

    get innerHTML() {
        return this._html;
    }

    /** Assigning markup empties the node, which is the only part that matters. */
    set innerHTML(value) {
        this._html = value === null || value === undefined ? '' : String(value);
        this.childNodes = [];
        this._text = '';
    }

    get children() {
        return this.childNodes.filter((c) => c instanceof El);
    }

    appendChild(node) {
        if (node && node.__fragment) {
            for (const child of node.childNodes.splice(0)) {
                child.parentNode = this;
                this.childNodes.push(child);
            }
            return node;
        }
        // A text node handed in as one is kept; a bare string becomes one. The
        // distinction is invisible in a browser and obvious here, because
        // wrapping a `Text` again renders it as `[object Object]`.
        const child = node instanceof El || node instanceof Text ? node : new Text(node);
        child.parentNode = this;
        this.childNodes.push(child);
        return child;
    }

    /** `ParentNode.append`: variadic and tolerant of the nullish children the
     *  scripts pass inline instead of filtering every array by hand. */
    append(...nodes) {
        for (const n of nodes) {
            if (n === null || n === undefined || n === false) continue;
            this.appendChild(n);
        }
    }

    removeChild(node) {
        const at = this.childNodes.indexOf(node);
        if (at >= 0) this.childNodes.splice(at, 1);
        if (node && typeof node === 'object') node.parentNode = null;
    }

    remove() {
        if (this.parentNode) this.parentNode.removeChild(this);
    }

    focus() {
        this.focused = true;
    }

    // --- events -----------------------------------------------------

    addEventListener(type, fn) {
        (this._listeners[type] || (this._listeners[type] = [])).push(fn);
    }

    removeEventListener(type, fn) {
        const list = this._listeners[type];
        if (!list) return;
        const at = list.indexOf(fn);
        if (at >= 0) list.splice(at, 1);
    }

    /** Fires the listeners for `type`, the way a click would. */
    fire(type, event) {
        const list = (this._listeners[type] || []).slice();
        const ev = Object.assign(
            { type, target: this, preventDefault() {}, stopPropagation() {} },
            event || {},
        );
        for (const fn of list) fn(ev);
        return list.length;
    }

    /** How many handlers of `type` are attached, to prove a binding exists. */
    countListeners(type) {
        return (this._listeners[type] || []).length;
    }

    // --- queries ----------------------------------------------------

    _walk(visit) {
        for (const child of this.childNodes) {
            if (!(child instanceof El)) continue;
            if (visit(child)) return true;
            if (child._walk(visit)) return true;
        }
        return false;
    }

    querySelector(selector) {
        let found = null;
        this._walk((el) => {
            if (matches(el, selector)) {
                found = el;
                return true;
            }
            return false;
        });
        return found || this._placeholder(selector);
    }

    querySelectorAll(selector) {
        const out = [];
        this._walk((el) => {
            if (matches(el, selector)) out.push(el);
            return false;
        });
        return out;
    }

    /**
     * A stand-in for an element the page does not declare.
     *
     * It is attached to `<body>` rather than floating free, because scripts ask
     * for a host to exist before creating one — `toast()` looks for `.toasts`
     * and only builds the container when it is missing. A detached placeholder
     * would answer that query and the toast would be written into a node
     * nothing can see.
     */
    _placeholder(selector) {
        const key = String(selector);
        if (this._bySelector.has(key)) return this._bySelector.get(key);
        const el = new El('div');
        el.id = key.startsWith('#') ? key.slice(1) : '';
        el.className = key.startsWith('.') ? key.slice(1) : '';
        el.placeholder = true;
        // One cache for the whole document, shared in both directions: a
        // placeholder looked up from `document` and the same one looked up from
        // a node the script built have to be the same node, or a test reads
        // attributes off an element nothing ever wrote to.
        el._bySelector = this._bySelector;
        this._bySelector.set(key, el);
        if (this.ownerDocument) this.ownerDocument.body.appendChild(el);
        return el;
    }
}

// -------------------------------------------------------------- the fetch

/**
 * Answers requests from a routing table the test writes.
 *
 * A route is `{ status, body }` or a function of the url, so a test can count
 * how many times a page was asked for. Every request is recorded in order,
 * which is what turns "the second page was never requested" into a one-line
 * assertion instead of a guess.
 */
export class FetchLog {
    constructor() {
        this.routes = [];
        this.requests = [];
        this.failNext = 0;
    }

    /** Later routes win, so a test can override a route set up by a helper. */
    on(match, reply) {
        this.routes.unshift({ match, reply });
        return this;
    }

    get urls() {
        return this.requests.map((r) => r.url);
    }

    /** Every url asked for that contains `match`, in order. */
    matched(match) {
        const hit = match instanceof RegExp ? (u) => match.test(u) : (u) => u.includes(match);
        return this.urls.filter(hit);
    }

    countOf(match) {
        return this.matched(match).length;
    }

    lastOf(match) {
        const hits = this.matched(match);
        return hits.length ? hits[hits.length - 1] : null;
    }

    clear() {
        this.requests = [];
    }

    handler() {
        const log = this;
        return async function fetchStub(input, options) {
            const url = String(input);
            const method = (options && options.method) || 'GET';
            log.requests.push({ url, method, options: options || {} });

            if (log.failNext > 0) {
                log.failNext -= 1;
                throw new TypeError('fetch failed');
            }
            const route = log.routes.find((r) => {
                const m = r.match;
                return m instanceof RegExp ? m.test(url) : url.includes(m);
            });
            if (!route) {
                return makeResponse(404, { error: { code: 'not_found', message: 'нет маршрута: ' + url } });
            }
            const reply = typeof route.reply === 'function' ? await route.reply(url, method) : route.reply;
            return makeResponse(
                reply && reply.status !== undefined ? reply.status : 200,
                reply && 'body' in reply ? reply.body : reply,
            );
        };
    }
}

function makeResponse(status, body) {
    const text = typeof body === 'string' ? body : JSON.stringify(body === undefined ? null : body);
    return {
        ok: status >= 200 && status < 300,
        status,
        statusText: status === 200 ? 'OK' : 'Status ' + status,
        headers: { get: () => null },
        async text() {
            return text;
        },
        async json() {
            return JSON.parse(text);
        },
    };
}

// ------------------------------------------------------------------ clock

/** A timer queue the test advances by hand, so nothing waits 2.6 real seconds. */
class Clock {
    constructor() {
        this.timers = new Map();
        this.next = 1;
        this.now = 0;
    }
    setTimeout = (fn, ms) => {
        const id = this.next++;
        this.timers.set(id, { fn, at: this.now + (ms || 0), seq: id });
        return id;
    };
    clearTimeout = (id) => {
        this.timers.delete(id);
    };
    /** Runs every timer due within `ms`, in scheduling order. */
    async advance(ms = 0) {
        const target = this.now + ms;
        for (;;) {
            const due = [...this.timers.entries()]
                .filter(([, t]) => t.at <= target)
                .sort((a, b) => a[1].at - b[1].at || a[1].seq - b[1].seq);
            if (due.length === 0) break;
            const [id, timer] = due[0];
            this.timers.delete(id);
            this.now = timer.at;
            timer.fn();
            await settle(2);
        }
        this.now = target;
        await settle(2);
    }
}

// ------------------------------------------------------------- the sandbox

/**
 * Builds the globals the frontend scripts see, plus the controls a test needs.
 *
 * `url` is the page url, so `catalog.js` reads the query string a visitor would
 * have arrived with.
 */
export function createEnv({ url = 'https://example.test/', lang = null } = {}) {
    const doc = {
        documentElement: new El('html'),
        body: new El('body'),
        title: '',
        _listeners: Object.create(null),
        _bySelector: new Map(),
    };
    doc.documentElement.ownerDocument = doc;
    doc.body.ownerDocument = doc;
    doc.createElement = (tag) => {
        const el = new El(tag);
        el.ownerDocument = doc;
        return el;
    };
    doc.createTextNode = (v) => new Text(v);
    doc.createDocumentFragment = () => {
        const frag = new El('#fragment');
        frag.__fragment = true;
        return frag;
    };
    // The tree is searched first, so a selector the script satisfied with a
    // node it built itself resolves to that node rather than to a placeholder.
    doc.querySelector = (sel) => doc.body.querySelector(sel);
    // The document is not special: its querySelectorAll walks the same tree as
    // any element, so a tab the page built is findable through it. Returning a
    // constant empty list would make every `document.querySelectorAll(...)`
    // lie, which is how the media tabs stayed unreachable from the suite.
    doc.querySelectorAll = (sel) => doc.body.querySelectorAll(sel);
    doc.getElementById = (id) => doc.querySelector('#' + id);
    doc.addEventListener = (type, fn) => {
        (doc._listeners[type] || (doc._listeners[type] = [])).push(fn);
    };
    doc.removeEventListener = (type, fn) => {
        const list = doc._listeners[type];
        if (!list) return;
        const at = list.indexOf(fn);
        if (at >= 0) list.splice(at, 1);
    };
    doc.dispatchEvent = (ev) => {
        for (const fn of (doc._listeners[ev && ev.type] || []).slice()) fn(ev);
        return true;
    };

    const storage = {
        _v: new Map(),
        getItem(k) {
            return this._v.has(String(k)) ? this._v.get(String(k)) : null;
        },
        setItem(k, v) {
            this._v.set(String(k), String(v));
        },
        removeItem(k) {
            this._v.delete(String(k));
        },
        clear() {
            this._v.clear();
        },
    };
    if (lang) storage.setItem('anime.lang', lang);

    const parsed = new URL(url);
    const location = {
        get href() {
            return parsed.href;
        },
        get pathname() {
            return parsed.pathname;
        },
        get search() {
            return parsed.search;
        },
        set href(v) {
            const next = new URL(String(v), parsed.href);
            parsed.pathname = next.pathname;
            parsed.search = next.search;
        },
    };

    const history = {
        entries: [],
        pushState(_s, _t, to) {
            this.entries.push(to);
        },
        replaceState(_s, _t, to) {
            this.entries.push(to);
        },
    };

    const log = new FetchLog();
    const clock = new Clock();
    const observers = [];
    const printed = [];

    const sandbox = {
        document: doc,
        localStorage: storage,
        location,
        history,
        fetch: log.handler(),
        setTimeout: clock.setTimeout,
        clearTimeout: clock.clearTimeout,
        console: {
            log: (...a) => printed.push(['log', ...a]),
            warn: (...a) => printed.push(['warn', ...a]),
            error: (...a) => printed.push(['error', ...a]),
        },
        matchMedia: (query) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }),
        scrollY: 0,
        scrollTo() {},
        addEventListener() {},
        removeEventListener() {},
        IntersectionObserver: class {
            constructor(cb, opts) {
                this.cb = cb;
                this.opts = opts || {};
                this.targets = [];
                observers.push(this);
            }
            observe(t) {
                this.targets.push(t);
            }
            disconnect() {}
        },
        CustomEvent: class CustomEvent {
            constructor(type, init) {
                this.type = type;
                this.detail = (init && init.detail) || null;
            }
        },
    };
    sandbox.window = sandbox;

    const env = {
        sandbox,
        doc,
        storage,
        location,
        history,
        log,
        clock,
        printed,
        settle,
        observers,

        /** Evaluates one of the frontend scripts in this environment. */
        load(name) {
            const source = readFrontend(name);
            // eslint-disable-next-line no-new-func
            const factory = new Function(...Object.keys(sandbox), `${source}\n;return window;`);
            factory(...Object.values(sandbox));
            return sandbox;
        },

        /** The observer the infinite scroll installed. */
        observer() {
            if (observers.length === 0) {
                throw new Error('скрипт не создал IntersectionObserver');
            }
            return observers[observers.length - 1];
        },

        /** Pretends the reader scrolled to the end of the grid. */
        async scroll() {
            this.observer().cb([{ isIntersecting: true }]);
            await settle();
        },

        /** The url the page is on after the last `pushState`. */
        currentUrl() {
            const last = history.entries[history.entries.length - 1];
            return last ? new URL(last, parsed.href) : parsed;
        },

        /** The node a selector resolves to, placeholders included. */
        node(selector) {
            return doc.querySelector(selector);
        },
    };
    return env;
}

/**
 * Text of an element and its descendants.
 *
 * The fallback to `innerHTML` is for the one thing this DOM cannot do: parse
 * markup. The frontend builds a few cells with `el('td', { html: value })`
 * rather than a text node, and asserting on those would otherwise read as an
 * empty cell. It is the raw string, entities and all, which is why the tests
 * that look at those cells use values with nothing to escape.
 */
export function textOf(node) {
    if (node === null || node === undefined) return '';
    if (typeof node === 'string') return node;
    if (typeof node.nodeValue === 'string') return node.nodeValue;
    if (node.childNodes) {
        if (node.childNodes.length === 0) return node.ownText || node.innerHTML || '';
        return node.childNodes.map(textOf).join('');
    }
    return String(node);
}

/** The label of the option a `select` currently points at. */
export function selectedText(select) {
    const chosen = select.children.find((o) => o.value === select.value);
    return chosen ? textOf(chosen) : select.value;
}

/** Every descendant of `node` that carries `className`, in document order. */
export function byClass(node, cls) {
    const out = [];
    const walk = (el) => {
        for (const child of el.childNodes) {
            if (!(child instanceof El)) continue;
            if (String(child.className || '').split(/\s+/).includes(cls)) out.push(child);
            walk(child);
        }
    };
    walk(node);
    return out;
}
