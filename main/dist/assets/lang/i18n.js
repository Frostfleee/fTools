// Interface language. The English text in index.html and the scripts is the
// key: at startup, and whenever the page changes, any text or label that
// matches a key is swapped for the chosen language. Text with values in it
// goes through t('Version {version}', { version }). Elements marked
// translate="no" (user text, file names) are left alone.
//
// Each language's translations are in a JSON file next to this one, English
// text to translation, read the first time that language is used.
(function () {
    const LANGUAGES = [
        { code: 'en', name: 'English' },
        { code: 'pt-BR', name: 'Português', file: 'pt-br.json' },
        { code: 'es', name: 'Español', file: 'es-es.json' },
        { code: 'fr', name: 'Français', file: 'fr-fr.json' },
        { code: 'zh-CN', name: '简体中文', file: 'zh-cn.json' },
    ];
    const ATTRS = ['aria-label', 'tooltip', 'placeholder', 'title'];
    const BASE = document.currentScript.src.replace(/[^/]*$/, '');

    // Language code to its translations (English key to text).
    const STRINGS = new Map();
    // Every key, and any translation back to its key, so text already shown
    // in one language can be switched to another.
    const keys = new Set();
    const reverse = new Map();

    // Synchronous on purpose: the app's scripts call t() as they start, so
    // the language has to be ready before they run.
    function load(code) {
        const file = LANGUAGES.find((l) => l.code === code)?.file;
        if (!file || STRINGS.has(code)) return;
        let table = new Map();
        try {
            const request = new XMLHttpRequest();
            request.open('GET', BASE + file, false);
            request.send();
            if (request.status !== 200 && request.status !== 0) throw new Error(`HTTP ${request.status}`);
            table = new Map(Object.entries(JSON.parse(request.responseText)));
        } catch (err) {
            console.error(`Could not load the ${code} translations:`, err);
        }
        STRINGS.set(code, table);
        for (const [key, text] of table) {
            keys.add(key);
            if (text && !key.includes('{') && !reverse.has(text)) reverse.set(text, key);
        }
    }

    function systemLanguage() {
        const tag = (navigator.languages?.[0] || navigator.language || 'en').toLowerCase();
        if (tag.startsWith('pt')) return 'pt-BR';
        if (tag.startsWith('es')) return 'es';
        if (tag.startsWith('fr')) return 'fr';
        if (tag.startsWith('zh')) return 'zh-CN';
        return 'en';
    }

    function savedLanguage() {
        try {
            const code = JSON.parse(localStorage.getItem('ftools:app-settings') || '{}').language;
            return LANGUAGES.some((l) => l.code === code) ? code : null;
        } catch {
            return null;
        }
    }

    let lang = savedLanguage() || systemLanguage();
    load(lang);

    // Every string t() built with values, so it can be rebuilt in another
    // language later.
    const built = new Map();

    function format(key, params) {
        const template = STRINGS.get(lang)?.get(key) || key;
        if (!params) return template;
        return template.replace(/\{(\w+)\}/g, (match, name) => (name in params ? String(params[name]) : match));
    }

    function t(key, params) {
        const text = format(key, params);
        if (params) {
            if (built.size > 4000) built.clear();
            built.set(text, { key, params });
        }
        return text;
    }

    // What a piece of text on screen means, whatever language it's in now.
    function lookup(text) {
        if (built.has(text)) return built.get(text);
        if (keys.has(text)) return { key: text };
        if (reverse.has(text)) return { key: reverse.get(text) };
        return null;
    }

    // Remembers what each text or label was translated from, since a few
    // words are the same for two keys in some language ("Enregistrer" is
    // both Record and Save in French).
    const memory = new WeakMap();

    function translated(owner, slot, value) {
        const known = memory.get(owner)?.[slot];
        const [, lead, core, trail] = /^(\s*)([\s\S]*?)(\s*)$/.exec(value);
        const found = known?.value === value ? known.found : core && lookup(core);
        if (!found) return value;
        // Values that were built by t() too (like a step inside a sentence) follow along.
        const params = found.params && Object.fromEntries(Object.entries(found.params).map(([k, v]) => {
            const inner = typeof v === 'string' && built.get(v);
            return [k, inner ? format(inner.key, inner.params) : v];
        }));
        const next = lead + t(found.key, params) + trail;
        if (!memory.has(owner)) memory.set(owner, {});
        memory.get(owner)[slot] = { value: next, found };
        return next;
    }

    const skipped = (el) => !el || el.closest('[translate="no"], script, style');

    function translateText(node) {
        if (skipped(node.parentElement)) return;
        const next = translated(node, 'text', node.data);
        if (next !== node.data) node.data = next;
    }

    function translateAttr(el, name) {
        const value = el.getAttribute(name);
        if (!value || skipped(el)) return;
        const next = translated(el, name, value);
        if (next !== value) el.setAttribute(name, next);
    }

    function translateTree(root) {
        if (root.nodeType === Node.TEXT_NODE) {
            translateText(root);
            return;
        }
        if (root.nodeType !== Node.ELEMENT_NODE) return;
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
        for (let node = root; node; node = walker.nextNode()) {
            if (node.nodeType === Node.TEXT_NODE) translateText(node);
            else ATTRS.forEach((name) => node.hasAttribute(name) && translateAttr(node, name));
        }
    }

    // The On/Off next to switches comes from CSS.
    function applyCss() {
        const style = document.documentElement.style;
        style.setProperty('--i18n-on', JSON.stringify(t('On')));
        style.setProperty('--i18n-off', JSON.stringify(t('Off')));
    }

    function apply() {
        document.documentElement.lang = lang;
        applyCss();
        translateTree(document.documentElement);
    }

    apply();
    new MutationObserver((records) => {
        for (const record of records) {
            if (record.type === 'characterData') translateText(record.target);
            else if (record.type === 'attributes') translateAttr(record.target, record.attributeName);
            else record.addedNodes.forEach(translateTree);
        }
    }).observe(document.documentElement, {
        subtree: true,
        childList: true,
        characterData: true,
        attributes: true,
        attributeFilter: ATTRS,
    });

    function setLanguage(code) {
        if (!LANGUAGES.some((l) => l.code === code) || code === lang) return;
        load(code);
        lang = code;
        apply();
        window.dispatchEvent(new CustomEvent('ftools-language', { detail: lang }));
    }

    window.t = t;
    window.i18n = {
        languages: LANGUAGES,
        get language() { return lang; },
        setLanguage,
    };
})();
