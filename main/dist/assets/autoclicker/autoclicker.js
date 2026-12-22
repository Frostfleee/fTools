// Auto Clicker tab. Two views of the same settings: Basic, six cards for the
// things most people change, and Advanced, every option. The bigger
// settings (inputs, speed, position, stop, apps) open as an editor with a
// back button. The click loop runs on the Rust side
// (src-tauri/src/autoclicker.rs): this file keeps the settings, sends them
// when Start is pressed and shows how the run is going.
(function () {
    const isTauri = '__TAURI_INTERNALS__' in window;
    const invoke = (cmd, args) => (isTauri
        ? window.__TAURI__.core.invoke(cmd, args)
        : Promise.reject(new Error(t('The Auto Clicker needs the fTools app.'))));
    const listen = (event, handler) => (isTauri ? window.__TAURI__.event.listen(event, handler) : Promise.resolve(() => {}));
    const $ = (id) => document.getElementById(id);

    const STORE = 'ftools:autoclicker-settings';
    const MAX_INPUTS = 15;
    const MAX_TARGETS = 50;
    const MAX_APPS = 50;
    const MAX_INTERVAL = 24 * 3600 * 1000;
    const CPS_WARN = 800;
    const LISTEN_TIMEOUT = 8000;
    const MODIFIER_WAIT = 1200;
    const MOUSE_BUTTONS = [
        ['left', 'Left'], ['right', 'Right'], ['middle', 'Middle'], ['back', 'Back'],
        ['forward', 'Forward'], ['scrollup', 'Scroll up'], ['scrolldown', 'Scroll down'],
    ];
    const TIME_UNITS = { s: 1000, min: 60000, h: 3600000 };
    const PRESETS = [1, 2, 5, 10, 20, 50, 100, 500];

    // ——— Settings ———

    const newId = () => (crypto.randomUUID ? crypto.randomUUID() : `i${Date.now()}${Math.random().toString(16).slice(2)}`);
    const int = (v, min, max, fallback) => (Number.isFinite(Number(v)) && v !== null && v !== '' ? Math.min(max, Math.max(min, Math.round(Number(v)))) : fallback);
    const oneOf = (v, list, fallback) => (list.includes(v) ? v : fallback);
    const newMouse = (button = 'left') => ({ id: newId(), type: 'mouse', button, key: null, hold: false });
    const newKey = (key = null) => ({ id: newId(), type: 'key', button: 'left', key, hold: false });

    function defaults() {
        return {
            tab: 'basic',
            inputs: [newMouse()],
            burst: 1, burstGap: 40, sequence: false,
            intervalMs: 100, randomPercent: 10, randomMs: 0, pressMs: 20, pressRandom: 12, startDelay: 0,
            stopMode: 'never', stopClicks: 100, stopTime: { value: 10, unit: 's' }, stopOnMove: false,
            position: 'cursor', targets: [], randomOrder: false, targetJitter: 0, returnCursor: false,
            appMode: 'all', apps: [],
            toggleKey: null,
        };
    }

    // Settings from older versions (a click type, a key, or a list of
    // actions, and a speed in clicks per second) become a list of inputs.
    function sanitize(raw) {
        const d = defaults();
        const s = raw && typeof raw === 'object' ? raw : {};
        let inputs = Array.isArray(s.inputs) ? s.inputs : null;
        let legacy = {};
        if (!inputs) {
            const mode = s.clickMode;
            if (mode === 'keyboard') inputs = s.clickKey ? [{ type: 'key', key: s.clickKey }] : [];
            else if (mode === 'multiple') {
                inputs = (Array.isArray(s.actions) ? s.actions : []).map((a) => (a?.type === 'keyboard'
                    ? { type: 'key', key: a.key } : { type: 'mouse', button: a?.mouseButton }));
            } else inputs = [{ type: 'mouse', button: s.clickType }];
            const cps = int(s.cps, 1, 1000, 10);
            legacy = {
                intervalMs: Math.round(1000 / cps),
                pressMs: int(s.holdTime, 1, 1000, d.pressMs),
                randomPercent: int(s.randomInterval, 0, 90, d.randomPercent),
            };
        }
        const stopTime = s.stopTime && typeof s.stopTime === 'object' ? s.stopTime : d.stopTime;
        return {
            tab: oneOf(s.tab, ['basic', 'advanced'], 'basic'),
            inputs: inputs.slice(0, MAX_INPUTS).filter((i) => i && (i.type === 'mouse' || i.type === 'key')).map((i) => (i.type === 'mouse'
                ? { id: i.id || newId(), type: 'mouse', button: oneOf(i.button, MOUSE_BUTTONS.map((b) => b[0]), 'left'), key: null, hold: Boolean(i.hold) }
                : { id: i.id || newId(), type: 'key', button: 'left', key: typeof i.key === 'string' && i.key ? i.key.slice(0, 40) : null, hold: Boolean(i.hold) })),
            burst: int(s.burst, 1, 10, d.burst),
            burstGap: int(s.burstGap, 1, 5000, d.burstGap),
            sequence: Boolean(s.sequence),
            intervalMs: int(s.intervalMs ?? legacy.intervalMs, 1, MAX_INTERVAL, d.intervalMs),
            randomPercent: int(s.randomPercent ?? legacy.randomPercent, 0, 90, d.randomPercent),
            randomMs: int(s.randomMs, 0, 10000, d.randomMs),
            pressMs: int(s.pressMs ?? legacy.pressMs, 1, 60000, d.pressMs),
            pressRandom: int(s.pressRandom, 0, 90, d.pressRandom),
            startDelay: int(s.startDelay, 0, 600000, d.startDelay),
            stopMode: oneOf(s.stopMode, ['never', 'clicks', 'time'], 'never'),
            stopClicks: int(s.stopClicks, 1, 100000000, d.stopClicks),
            stopTime: { value: int(stopTime.value, 1, 99999, 10), unit: oneOf(stopTime.unit, Object.keys(TIME_UNITS), 's') },
            stopOnMove: Boolean(s.stopOnMove),
            position: oneOf(s.position, ['cursor', 'targets'], 'cursor'),
            targets: (Array.isArray(s.targets) ? s.targets : []).slice(0, MAX_TARGETS)
                .filter((p) => p && Number.isFinite(Number(p.x)) && Number.isFinite(Number(p.y)))
                .map((p) => ({ x: int(p.x, -100000, 100000, 0), y: int(p.y, -100000, 100000, 0) })),
            randomOrder: Boolean(s.randomOrder),
            targetJitter: int(s.targetJitter, 0, 500, 0),
            returnCursor: Boolean(s.returnCursor),
            appMode: oneOf(s.appMode, ['all', 'only', 'except'], 'all'),
            apps: (Array.isArray(s.apps) ? s.apps : []).slice(0, MAX_APPS).map((a) => String(a).slice(0, 100)).filter(Boolean),
            toggleKey: typeof s.toggleKey === 'string' && s.toggleKey ? s.toggleKey.slice(0, 40) : null,
        };
    }

    function load() {
        try {
            return sanitize(JSON.parse(localStorage.getItem(STORE) || '{}'));
        } catch (err) {
            console.error('Could not load autoclicker settings:', err);
            return sanitize({});
        }
    }

    let state = load();
    let running = false;
    let listening = false;

    function save() {
        try {
            localStorage.setItem(STORE, JSON.stringify(state));
        } catch (err) {
            console.error('Could not save autoclicker settings:', err);
        }
    }

    const timeMs = (stopTime) => stopTime.value * TIME_UNITS[stopTime.unit];

    // ——— Small helpers ———

    function el(tag, cls, text) {
        const node = document.createElement(tag);
        if (cls) node.className = cls;
        if (text != null) node.textContent = text;
        return node;
    }
    const codicon = (name, extra = '') => {
        const icon = el('i', `codicon codicon-${name} ${extra}`.trim());
        icon.setAttribute('aria-hidden', 'true');
        return icon;
    };
    const ownIcon = (name) => {
        const icon = el('i', `icon ${name}`);
        icon.setAttribute('aria-hidden', 'true');
        return icon;
    };
    const userText = (node) => {
        node.setAttribute('translate', 'no');
        return node;
    };

    function announce(text) {
        const live = $('ac-live');
        live.textContent = '';
        setTimeout(() => { live.textContent = text; }, 50);
    }

    // Every control that shows a setting registers here, so a change in one
    // place (a speed preset, a reset) updates all the others.
    const live = new Set();
    // Controls made while an editor is open belong to it and go with it.
    let scope = null;
    function register(control) {
        live.add(control);
        scope?.push(control);
    }
    function refreshAll(except) {
        live.forEach((c) => c !== except && c.refresh());
    }
    function changed(source) {
        save();
        refreshAll(source);
    }

    const fmt = (n) => (n < 10 ? String(Math.round(n * 10) / 10) : String(Math.round(n)));

    function describeInputs() {
        const names = state.inputs.map((i) => (i.type === 'mouse'
            ? t(MOUSE_BUTTONS.find((b) => b[0] === i.button)[1]) : (i.key || t('None'))));
        if (!names.length) return t('None');
        return names.length <= 2 ? names.join(' + ') : t('{count} inputs', { count: names.length });
    }
    function describeSpeed() {
        const ms = state.intervalMs;
        if (ms < 1000) return `${fmt(1000 / ms)} CPS`;
        const h = Math.floor(ms / 3600000);
        const m = Math.floor((ms % 3600000) / 60000);
        const sec = (ms % 60000) / 1000;
        const time = [h && `${h} ${t('h')}`, m && `${m} ${t('min')}`, sec && `${fmt(sec)} ${t('s')}`].filter(Boolean).join(' ');
        return t('Every {time}', { time });
    }
    function describePosition() {
        if (state.position === 'cursor') return t('Cursor');
        const n = state.targets.length;
        return t(n === 1 ? '{count} target' : '{count} targets', { count: n });
    }
    function describeStop() {
        if (state.stopMode === 'clicks') return t('After {n} clicks', { n: state.stopClicks.toLocaleString() });
        if (state.stopMode === 'time') return t('After {n} {unit}', { n: state.stopTime.value, unit: t(state.stopTime.unit) });
        return t('Never');
    }
    function describeApps() {
        if (state.appMode === 'all' || !state.apps.length) return t(state.appMode === 'all' ? 'All apps' : 'None');
        const first = state.apps[0].replace(/\.exe$/i, '');
        return t(state.appMode === 'only' ? 'Only in {app}' : 'Not in {app}', { app: first + (state.apps.length > 1 ? ` +${state.apps.length - 1}` : '') });
    }

    // ——— Controls ———

    // A number with its unit. The setting is clamped as it's typed and an
    // empty field goes back to its lowest value.
    function numberField({ get, set, min, max, unit, label }) {
        const wrap = el('label', 'number-input');
        const input = el('input');
        input.type = 'number';
        input.min = min;
        input.max = max;
        input.setAttribute('aria-label', label);
        input.autocomplete = 'off';
        const fit = () => { input.style.width = `${Math.max(1, (input.value || '').length)}ch`; };
        input.addEventListener('keydown', (e) => {
            if (['e', 'E', '+', '-', '.'].includes(e.key)) e.preventDefault();
        });
        input.addEventListener('input', () => {
            if (input.value === '') return;
            const v = Math.min(max, Math.max(min, Math.round(Number(input.value) || 0)));
            if (String(v) !== input.value) input.value = v;
            fit();
            set(v);
            changed(control);
        });
        input.addEventListener('blur', () => {
            if (input.value === '') set(min);
            control.refresh();
            changed(control);
        });
        wrap.append(input);
        if (unit) wrap.append(el('span', 'unit', unit));
        const control = {
            node: wrap,
            input,
            refresh() {
                if (document.activeElement !== input) input.value = get();
                fit();
            },
        };
        control.refresh();
        register(control);
        return control;
    }

    function segmented({ options, get, set, label, onChange }) {
        const group = el('div', 'segmented');
        group.setAttribute('role', 'radiogroup');
        group.setAttribute('aria-label', label);
        const buttons = options.map(([value, text, tip]) => {
            const b = el('button', '', text);
            b.type = 'button';
            b.setAttribute('role', 'radio');
            b.dataset.value = value;
            if (tip) b.setAttribute('tooltip', tip);
            b.addEventListener('click', () => {
                set(value);
                changed();
                onChange?.(value);
            });
            return b;
        });
        group.append(...buttons);
        group.addEventListener('keydown', (e) => {
            const index = buttons.indexOf(document.activeElement);
            const next = { ArrowRight: index + 1, ArrowDown: index + 1, ArrowLeft: index - 1, ArrowUp: index - 1, Home: 0, End: buttons.length - 1 }[e.key];
            if (index === -1 || next === undefined) return;
            e.preventDefault();
            const b = buttons[(next + buttons.length) % buttons.length];
            b.focus({ preventScroll: true });
            b.click();
        });
        const control = {
            node: group,
            refresh() {
                const current = get();
                buttons.forEach((b) => {
                    const on = b.dataset.value === String(current);
                    b.classList.toggle('selected', on);
                    b.setAttribute('aria-checked', String(on));
                    b.tabIndex = on ? 0 : -1;
                });
                // Nothing selected (a value only Advanced can set): still reachable.
                if (!buttons.some((b) => b.tabIndex === 0)) buttons[0].tabIndex = 0;
            },
        };
        control.refresh();
        register(control);
        return control;
    }

    function switchField({ get, set, label }) {
        const wrap = el('label', 'switch');
        const box = el('input');
        box.type = 'checkbox';
        box.setAttribute('aria-label', label);
        wrap.append(box, el('span', 'slider round'));
        box.addEventListener('change', () => {
            set(box.checked);
            changed(control);
        });
        const control = { node: wrap, refresh() { box.checked = get(); } };
        control.refresh();
        register(control);
        return control;
    }

    // A button that shows a value and opens its editor.
    function sheetButton({ text, sheet, label }) {
        const b = el('button', 'small-button ac-value');
        b.type = 'button';
        const span = el('span', 'ac-value-text');
        b.append(span, codicon('chevron-right', 'ac-chevron'));
        b.addEventListener('click', () => openSheet(sheet, b));
        const control = {
            node: b,
            refresh() {
                span.textContent = text();
                b.setAttribute('aria-label', `${label}, ${span.textContent}`);
            },
        };
        control.refresh();
        register(control);
        return control;
    }

    // A button for a key: click, then press the key (or Esc for none).
    function keyField({ get, set, label }) {
        const b = el('button', 'key-input');
        b.type = 'button';
        b.setAttribute('tooltip', t('Click, then press the key'));
        b.addEventListener('click', () => captureKey(b, (key) => {
            set(key);
            changed(control);
            b.focus({ preventScroll: true });
        }));
        const control = {
            node: b,
            refresh() {
                if (b.classList.contains('listening')) return;
                showKey(b, b, get());
                b.setAttribute('aria-label', `${label}, ${get() || t('None')}`);
            },
        };
        control.refresh();
        register(control);
        return control;
    }

    const MODS = ['Control', 'Shift', 'Alt'];
    const comboName = (mods, extra) => [...MODS.filter((m) => mods.includes(m)).map((m) => KEY_DISPLAY_NAMES[m] || m), ...(extra ? [extra] : [])].join(' + ');

    // Waits for a key combination. Modifiers held alone for a moment count
    // as the key; Esc removes it; clicking elsewhere or waiting too long
    // leaves it as it was.
    function captureKey(button, onDone) {
        if (button.classList.contains('listening')) return;
        const before = button.textContent;
        let mods = [];
        let modTimer = null;
        listening = true;
        announce(t('Press the keys. Escape removes the key.'));
        button.classList.add('listening');
        button.textContent = t('Press any key...');
        const end = () => {
            clearTimeout(modTimer);
            clearTimeout(idle);
            listening = false;
            document.removeEventListener('keydown', onKey, true);
            document.removeEventListener('pointerdown', onPointer, true);
            window.removeEventListener('blur', cancel);
            button.classList.remove('listening');
        };
        const cancel = () => {
            end();
            button.textContent = before;
        };
        const commit = (value) => {
            end();
            onDone(value);
        };
        const idle = setTimeout(cancel, LISTEN_TIMEOUT);
        const onPointer = (e) => {
            if (!button.contains(e.target)) cancel();
        };
        const onKey = (e) => {
            e.preventDefault();
            e.stopPropagation();
            clearTimeout(idle);
            if (e.key === 'Escape' || e.key === 'Meta') {
                commit(null);
            } else if (MODS.includes(e.key)) {
                if (e.repeat) return;
                if (!mods.includes(e.key)) mods.push(e.key);
                button.textContent = comboName(mods);
                clearTimeout(modTimer);
                modTimer = setTimeout(() => commit(comboName(mods)), MODIFIER_WAIT);
            } else if (!e.repeat) {
                commit(comboName(mods, getKeyDisplayName(e)));
            }
        };
        document.addEventListener('keydown', onKey, true);
        document.addEventListener('pointerdown', onPointer, true);
        window.addEventListener('blur', cancel);
    }

    // A choice from a list, in the app's own dropdown.
    function dropdown({ options, get, set, label }) {
        const select = el('select', 'dropdown');
        options.forEach(([value, text]) => {
            const o = el('option', '', text);
            o.value = value;
            select.append(o);
        });
        const b = el('button', 'small-button ac-value');
        b.type = 'button';
        const span = el('span', 'ac-value-text');
        b.append(span, codicon('chevron-down', 'ac-chevron'));
        select.value = get();
        select.setAttribute('aria-label', label);
        initCustomDropdown(select, b);
        select.addEventListener('change', () => {
            set(select.value);
            changed(control);
        });
        const control = {
            node: b,
            select,
            refresh() {
                select.value = get();
                span.textContent = select.options[select.selectedIndex]?.textContent || '';
                b.setAttribute('aria-label', `${label}, ${span.textContent}`);
            },
        };
        control.refresh();
        register(control);
        return control;
    }

    // Dropdowns put their list on the page; this removes those of controls
    // that are going away.
    function dropControls(controls) {
        controls.forEach((c) => {
            c.select?.__dropdownPopup?.remove();
            live.delete(c);
        });
    }

    // ——— Layout ———

    const root = $('ac-root');
    const mainView = el('div', 'ac-view active');
    const sheetView = el('div', 'ac-view');
    root.append(mainView, sheetView);

    // A card: an icon, a name and what you change it with.
    function tile({ icon, name, tip, control, sheet }) {
        const t1 = el('div', 'ac-tile');
        const i = icon.startsWith('icon-') ? ownIcon(icon) : codicon(icon);
        i.classList.add('ac-tile-icon');
        const label = el('span', 'ac-tile-name', name);
        // A name that's cut off can still be read: it's the tooltip.
        t1.setAttribute('tooltip', tip || name);
        t1.append(i, label, control.node);
        t1.addEventListener('mousedown', (e) => {
            if (e.button !== 0 || e.target.closest('button, input, label, .segmented')) return;
            e.preventDefault();
            const inner = control.input || control.node.querySelector?.('input, button') || control.node;
            if (control.input) {
                inner.focus();
                try {
                    inner.setSelectionRange(inner.value.length, inner.value.length);
                } catch (_) {}
            } else if (inner.tagName === 'BUTTON') {
                inner.focus();
                inner.click();
            } else if (control.node.matches('.switch')) {
                control.node.querySelector('input').click();
            }
        });
        return t1;
    }

    // ——— Controls on the main view ———

    const burstControl = () => segmented({
        options: [[1, '1×', t('Single click')], [2, '2×', t('Double click')], [3, '3×', t('Triple click')]],
        get: () => state.burst,
        set: (v) => { state.burst = Number(v); },
        label: t('Click type'),
    });

    const inputsButton = () => sheetButton({ text: describeInputs, sheet: 'inputs', label: t('Inputs') });
    const speedButton = () => sheetButton({ text: describeSpeed, sheet: 'speed', label: t('Speed') });
    const positionButton = () => sheetButton({ text: describePosition, sheet: 'position', label: t('Position') });
    const stopButton = () => sheetButton({ text: describeStop, sheet: 'stop', label: t('Stop') });
    const appsButton = () => sheetButton({ text: describeApps, sheet: 'apps', label: t('Apps') });

    const toggleKeyField = () => keyField({
        get: () => state.toggleKey,
        set: (key) => setToggleKey(key),
        label: t('Toggle key'),
    });

    // Header, shared by both views.
    function header() {
        const head = el('div', 'ac-head');
        const tabs = segmented({
            options: [['basic', t('Basic')], ['advanced', t('Advanced')]],
            get: () => state.tab,
            set: (v) => { state.tab = v; },
            label: t('Settings level'),
            onChange: showTab,
        });
        tabs.node.setAttribute('role', 'tablist');
        tabs.node.querySelectorAll('button').forEach((b) => b.setAttribute('role', 'tab'));
        const reset = el('button', 'small-button icon-only');
        reset.type = 'button';
        reset.setAttribute('tooltip', t('Reset all settings'));
        reset.setAttribute('aria-label', t('Reset all settings'));
        reset.append(codicon('discard'));
        reset.addEventListener('click', resetSettings);
        head.append(tabs.node, el('div', 'ac-spacer'), reset);
        return head;
    }

    const basicPanel = el('div', 'ac-panel ac-basic');
    const advancedPanel = el('div', 'ac-panel ac-advanced');

    function buildBasic() {
        basicPanel.append(
            tile({ icon: 'icon-mouse', name: t('Inputs'), tip: t('What to click or press'), control: inputsButton() }),
            tile({ icon: 'layers', name: t('Click type'), control: burstControl() }),
            tile({ icon: 'dashboard', name: t('Speed'), tip: t('How fast, how random, how long each press lasts'), control: speedButton() }),
            tile({ icon: 'target', name: t('Position'), tip: t('Where to click'), control: positionButton() }),
            tile({ icon: 'stop-circle', name: t('Stop'), tip: t('When to stop, and a start delay'), control: stopButton() }),
            tile({ icon: 'record-keys', name: t('Toggle key'), tip: t('Starts and stops clicking, from any app'), control: toggleKeyField() }),
        );
    }

    function buildAdvanced() {
        const section = (name) => advancedPanel.append(el('div', 'ac-section', name));
        const num = (key, min, max, unit, label) => numberField({ get: () => state[key], set: (v) => { state[key] = v; }, min, max, unit, label });
        const seg = (key, options, label, onChange) => segmented({ options, get: () => state[key], set: (v) => { state[key] = v; }, label, onChange });
        const add = (icon, name, control, tip) => advancedPanel.append(tile({ icon, name, tip, control }));

        section(t('Inputs'));
        add('icon-mouse', t('Inputs'), inputsButton(), t('What to click or press'));
        add('layers', t('Presses per click'), num('burst', 1, 10, '×', t('Presses per click')), t('2 is a double click, 3 a triple click'));
        add('arrow-both', t('Press gap'), num('burstGap', 1, 5000, 'ms', t('Gap between presses, milliseconds')));
        add('list-ordered', t('Send'), seg('sequence', [[false, t('Together')], [true, t('In turn')]], t('How inputs are sent')),
            t('Together: every input each click. In turn: one input per click'));

        section(t('Timing'));
        add('dashboard', t('Speed'), speedButton(), t('Clicks per second, or the time between clicks'));
        add('pulse', t('Random offset'), num('randomPercent', 0, 90, '%', t('Random offset, percent')), t('Varies each wait by up to this much'));
        add('pulse', t('Random offset ±'), num('randomMs', 0, 10000, 'ms', t('Random offset, milliseconds')), t('Also varies each wait by up to this many ms'));
        add('icon-hold-time', t('Hold time'), num('pressMs', 1, 60000, 'ms', t('Hold time, milliseconds')), t('How long each press lasts'));
        add('icon-hold-time', t('Hold variation'), num('pressRandom', 0, 90, '%', t('Hold variation, percent')));
        add('clock', t('Start delay'), num('startDelay', 0, 600000, 'ms', t('Start delay, milliseconds')), t('Wait this long after Start'));

        section(t('Position'));
        add('target', t('Click at'), seg('position', [['cursor', t('Cursor')], ['targets', t('Targets')]], t('Where to click')));
        add('location', t('Targets'), positionButton(), t('Points on the screen to click'));
        add('list-ordered', t('Order'), seg('randomOrder', [[false, t('In turn')], [true, t('Random')]], t('Order of the targets')));
        add('symbol-ruler', t('Spread'), num('targetJitter', 0, 500, 'px', t('Spread, pixels')), t('Clicks land up to this far from the target'));
        add('discard', t('Return cursor'), switchField({ get: () => state.returnCursor, set: (v) => { state.returnCursor = v; }, label: t('Return the cursor when done') }),
            t('Puts the cursor back where it was when clicking ends'));

        section(t('Stop'));
        add('stop-circle', t('Stop'), stopButton(), t('When to stop'));
        add('move', t('Stop if mouse moves'), switchField({ get: () => state.stopOnMove, set: (v) => { state.stopOnMove = v; }, label: t('Stop if the mouse moves') }),
            t('Stops as soon as you move the mouse'));

        section(t('Apps'));
        add('browser', t('Run in'), seg('appMode', [['all', t('All')], ['only', t('Only')], ['except', t('Except')]], t('Where it runs')),
            t('All apps, only the listed apps, or all except them'));
        add('list-selection', t('Apps'), appsButton());

        section(t('General'));
        add('record-keys', t('Toggle key'), toggleKeyField(), t('Starts and stops clicking, from any app'));
    }

    function showTab() {
        const advanced = state.tab === 'advanced';
        basicPanel.hidden = advanced;
        advancedPanel.hidden = !advanced;
        $('autoclicker').dataset.tab = state.tab;
    }

    // ——— Editors (inputs, speed, position, stop, apps) ———

    let sheetControls = [];
    let sheetOrigin = null;
    let sheetName = null;
    let pick = null;

    const sheets = {
        inputs: { title: 'Inputs', build: buildInputs },
        speed: { title: 'Speed', build: buildSpeed },
        position: { title: 'Position', build: buildPosition },
        stop: { title: 'Stop', build: buildStop },
        apps: { title: 'Apps', build: buildApps },
    };

    function openSheet(name, origin) {
        if (running) return;
        cancelPick();
        sheetName = name;
        sheetOrigin = origin;
        closeSheetContents();
        scope = sheetControls;
        const sheet = sheets[name];
        const head = el('div', 'ac-sheet-head');
        const back = el('button', 'small-button icon-only');
        back.type = 'button';
        back.setAttribute('tooltip', t('Back'));
        back.setAttribute('aria-label', t('Back to the Auto Clicker'));
        back.append(codicon('arrow-left'));
        back.addEventListener('click', closeSheet);
        head.append(back, el('div', 'ac-sheet-title', t(sheet.title)));
        const body = el('div', 'ac-sheet-body');
        sheetView.replaceChildren(head, body);
        sheet.build(body);
        $('autoclicker').setAttribute('sheet', '');
        mainView.classList.remove('active');
        sheetView.classList.add('active');
        back.focus({ preventScroll: true });
    }

    function closeSheetContents() {
        scope = null;
        dropControls(sheetControls);
        sheetControls = [];
    }

    function closeSheet() {
        if (!sheetName) return;
        cancelPick();
        closeSheetContents();
        sheetName = null;
        $('autoclicker').removeAttribute('sheet');
        sheetView.classList.remove('active');
        mainView.classList.add('active');
        refreshAll();
        const origin = sheetOrigin;
        sheetOrigin = null;
        origin?.focus({ preventScroll: true });
    }

    document.addEventListener('keydown', (e) => {
        if (e.key !== 'Escape' || e.defaultPrevented || !sheetName || listening) return;
        if (document.querySelector('.app-dialog.show, .dropdown-popup:popover-open')) return;
        e.preventDefault();
        closeSheet();
    });

    const row = (cls = '') => el('div', `ac-row ${cls}`.trim());
    const rowLabel = (text) => el('span', 'ac-row-label', text);

    // — Inputs —

    function buildInputs(body) {
        const list = el('div', 'ac-list');
        list.setAttribute('role', 'list');
        list.setAttribute('aria-label', t('Inputs'));
        const foot = row('ac-foot');
        const addKey = el('button', 'small-button compact');
        addKey.type = 'button';
        addKey.append(codicon('add'), t('Add key'));
        const addButton = el('button', 'small-button compact');
        addButton.type = 'button';
        addButton.append(codicon('add'), t('Add button'));
        const count = el('span', 'ac-count');
        const order = segmented({
            options: [[false, t('Together'), t('Every input each click')], [true, t('In turn'), t('One input per click, in turn')]],
            get: () => state.sequence,
            set: (v) => { state.sequence = v; },
            label: t('How inputs are sent'),
        });
        foot.append(addKey, addButton, el('div', 'ac-spacer'), count, order.node);
        body.append(list, foot);
        let dropdowns = [];

        const render = (focusId) => {
            dropControls(dropdowns);
            dropdowns = [];
            list.replaceChildren();
            if (!state.inputs.length) list.append(el('div', 'ac-empty', t('Nothing to press yet. Add a key or a mouse button.')));
            state.inputs.forEach((input, index) => {
                const r = row('ac-input');
                r.setAttribute('role', 'listitem');
                r.dataset.id = input.id;
                r.append(el('span', 'ac-num', String(index + 1)));
                r.lastChild.setAttribute('aria-hidden', 'true');
                let main;
                if (input.type === 'mouse') {
                    r.append(ownIcon('icon-mouse'));
                    const drop = dropdown({
                        options: MOUSE_BUTTONS.map(([v, n]) => [v, t(n)]),
                        get: () => input.button,
                        set: (v) => { input.button = v; if (v.startsWith('scroll')) input.hold = false; render(input.id); },
                        label: t('Input {n}, mouse button', { n: index + 1 }),
                    });
                    dropdowns.push(drop);
                    main = drop.node;
                    main.dataset.fk = input.id;
                } else {
                    r.append(codicon('keyboard'));
                    const field = keyField({
                        get: () => input.key,
                        set: (key) => {
                            if (key && key === state.toggleKey) {
                                triggerWarn('ac-action-key-conflict');
                                return;
                            }
                            input.key = key;
                        },
                        label: t('Input {n}, key', { n: index + 1 }),
                    });
                    dropdowns.push(field);
                    main = field.node;
                    main.dataset.fk = input.id;
                }
                const hold = el('button', `small-button compact ac-hold${input.hold ? ' selected' : ''}`, t('Hold'));
                hold.type = 'button';
                hold.setAttribute('aria-pressed', String(input.hold));
                hold.setAttribute('tooltip', t('Keeps it held down the whole time, instead of clicking it'));
                hold.disabled = input.type === 'mouse' && input.button.startsWith('scroll');
                hold.addEventListener('click', () => {
                    input.hold = !input.hold;
                    save();
                    render(input.id);
                });
                const remove = el('button', 'remove-button');
                remove.type = 'button';
                remove.setAttribute('tooltip', t('Remove'));
                remove.setAttribute('aria-label', t('Remove input {n}', { n: index + 1 }));
                remove.append(codicon('close'));
                remove.addEventListener('click', () => {
                    state.inputs.splice(index, 1);
                    save();
                    render();
                    const rows = list.querySelectorAll('.remove-button');
                    (rows[Math.min(index, rows.length - 1)] || addKey).focus({ preventScroll: true });
                    announce(t('Input {n} removed.', { n: index + 1 }));
                });
                r.append(main, el('div', 'ac-spacer'), hold, remove);
                list.append(r);
            });
            const full = state.inputs.length >= MAX_INPUTS;
            addKey.disabled = full;
            addButton.disabled = full;
            count.textContent = `${state.inputs.length} / ${MAX_INPUTS}`;
            if (focusId) list.querySelector(`[data-fk="${focusId}"]`)?.focus({ preventScroll: true });
        };

        const add = (input, startListening) => {
            state.inputs.push(input);
            save();
            render(input.id);
            list.scrollTop = list.scrollHeight;
            if (startListening) list.querySelector(`[data-fk="${input.id}"]`)?.click();
        };
        addKey.addEventListener('click', () => add(newKey(), true));
        addButton.addEventListener('click', () => add(newMouse(), false));
        render();
    }

    // — Speed —

    const sliderPosition = (ms) => Math.round((Math.log10(Math.min(1000, Math.max(1, 1000 / ms))) / 3) * 1000);
    const positionToMs = (p) => Math.max(1, Math.round(1000 / 10 ** ((p / 1000) * 3)));

    function buildSpeed(body) {
        const interval = row('ac-interval');
        interval.append(rowLabel(t('Interval')));
        const parts = [['h', 3600000, 24], ['min', 60000, 59], ['s', 1000, 59], ['ms', 1, 999]];
        const fields = parts.map(([unit, size, max]) => {
            const field = numberField({
                get: () => Math.floor(state.intervalMs / size) % (unit === 'h' ? 100 : max + 1),
                set: () => {},
                min: 0, max: unit === 'h' ? 24 : max, unit: t(unit), label: t('Interval, {unit}', { unit: t(unit) }),
            });
            field.input.addEventListener('input', () => {
                if (field.input.value === '') return;
                const total = fields.reduce((sum, f, i) => sum + Number(f.input.value || 0) * parts[i][1], 0);
                state.intervalMs = Math.min(MAX_INTERVAL, Math.max(1, total));
                warnFast();
                save();
                refreshAll(field);
            });
            field.input.addEventListener('blur', () => {
                state.intervalMs = Math.min(MAX_INTERVAL, Math.max(1, state.intervalMs));
                save();
                refreshAll();
            });
            return field;
        });
        interval.append(...fields.map((f) => f.node));

        const slider = el('input', 'ac-slider');
        slider.type = 'range';
        slider.min = 0;
        slider.max = 1000;
        slider.setAttribute('aria-label', t('Click speed'));
        const readout = el('span', 'ac-readout');
        const sliderRow = row('ac-slider-row');
        sliderRow.append(rowLabel(t('Speed')), slider, readout);
        slider.addEventListener('input', () => {
            state.intervalMs = positionToMs(Number(slider.value));
            warnFast();
            save();
            refreshAll(sliderControl);
        });
        const sliderControl = {
            refresh() {
                if (document.activeElement !== slider) slider.value = sliderPosition(state.intervalMs);
                const fill = (Number(slider.value) / 1000) * 100;
                slider.style.setProperty('--fill', `${fill}%`);
                readout.textContent = describeSpeed();
                slider.setAttribute('aria-valuetext', describeSpeed());
            },
        };
        sliderControl.refresh();
        slider.addEventListener('input', () => sliderControl.refresh());
        live.add(sliderControl);

        const presets = row('ac-presets');
        presets.append(rowLabel(t('Presets')));
        PRESETS.forEach((cps) => {
            const b = el('button', 'small-button compact', String(cps));
            b.type = 'button';
            b.setAttribute('aria-label', t('{n} clicks per second', { n: cps }));
            b.addEventListener('click', () => {
                state.intervalMs = Math.round(1000 / cps);
                changed();
            });
            presets.append(b);
        });

        // How much each wait varies, and how long each press lasts.
        const more = row();
        more.append(
            rowLabel(t('Random ±')),
            numberField({ get: () => state.randomPercent, set: (v) => { state.randomPercent = v; }, min: 0, max: 90, unit: '%', label: t('Random offset, percent') }).node,
            numberField({ get: () => state.randomMs, set: (v) => { state.randomMs = v; }, min: 0, max: 10000, unit: 'ms', label: t('Random offset, milliseconds') }).node,
            el('div', 'ac-spacer'),
            rowLabel(t('Hold')),
            numberField({ get: () => state.pressMs, set: (v) => { state.pressMs = v; }, min: 1, max: 60000, unit: 'ms', label: t('Hold time, milliseconds') }).node,
            numberField({ get: () => state.pressRandom, set: (v) => { state.pressRandom = v; }, min: 0, max: 90, unit: '%', label: t('Hold variation, percent') }).node,
        );
        body.append(interval, sliderRow, presets, more);
    }

    let fastWarned = false;
    function warnFast() {
        const fast = state.intervalMs < 1000 / CPS_WARN;
        if (fast && !fastWarned) triggerWarn('ac-cps-high');
        fastWarned = fast;
    }

    // — Position —

    function buildPosition(body) {
        const top = row();
        const where = segmented({
            options: [['cursor', t('Cursor'), t('Click wherever the cursor is')], ['targets', t('Targets'), t('Click the points below, in turn')]],
            get: () => state.position,
            set: (v) => { state.position = v; },
            label: t('Where to click'),
        });
        top.append(rowLabel(t('Click at')), where.node, el('div', 'ac-spacer'),
            rowLabel(t('Order')),
            segmented({
                options: [[false, t('In turn')], [true, t('Random')]],
                get: () => state.randomOrder,
                set: (v) => { state.randomOrder = v; },
                label: t('Order of the targets'),
            }).node);
        const list = el('div', 'ac-list ac-targets');
        list.setAttribute('role', 'list');
        list.setAttribute('aria-label', t('Targets'));
        const foot = row('ac-foot');
        const pickButton = el('button', 'small-button compact featured');
        pickButton.type = 'button';
        pickButton.setAttribute('tooltip', t('Click anywhere on the screen to add that point. Esc cancels.'));
        pickButton.append(codicon('target'), t('Pick on screen'));
        const clear = el('button', 'small-button compact', t('Clear'));
        clear.type = 'button';
        const extras = [
            rowLabel(t('Spread')),
            numberField({ get: () => state.targetJitter, set: (v) => { state.targetJitter = v; }, min: 0, max: 500, unit: 'px', label: t('Spread, pixels') }).node,
            rowLabel(t('Return')),
            switchField({ get: () => state.returnCursor, set: (v) => { state.returnCursor = v; }, label: t('Return the cursor when done') }).node,
        ];
        foot.append(pickButton, clear, el('div', 'ac-spacer'), ...extras);
        body.append(top, list, foot);

        let fields = [];
        const render = () => {
            dropControls(fields);
            fields = [];
            list.replaceChildren();
            if (!state.targets.length) list.append(el('div', 'ac-empty', t('No targets yet. Pick points on the screen.')));
            state.targets.forEach((target, index) => {
                const r = row('ac-input');
                r.setAttribute('role', 'listitem');
                r.append(el('span', 'ac-num', String(index + 1)));
                const x = numberField({ get: () => target.x, set: (v) => { target.x = v; }, min: -100000, max: 100000, unit: '', label: t('Target {n} X position', { n: index + 1 }) });
                const y = numberField({ get: () => target.y, set: (v) => { target.y = v; }, min: -100000, max: 100000, unit: '', label: t('Target {n} Y position', { n: index + 1 }) });
                x.node.prepend(el('span', '', 'X'));
                y.node.prepend(el('span', '', 'Y'));
                fields.push(x, y);
                const remove = el('button', 'remove-button');
                remove.type = 'button';
                remove.setAttribute('tooltip', t('Remove'));
                remove.setAttribute('aria-label', t('Remove target {n}', { n: index + 1 }));
                remove.append(codicon('close'));
                remove.addEventListener('click', () => {
                    state.targets.splice(index, 1);
                    save();
                    refreshAll();
                    render();
                    (list.querySelectorAll('.remove-button')[Math.min(index, state.targets.length - 1)] || pickButton).focus({ preventScroll: true });
                });
                r.append(x.node, y.node, el('div', 'ac-spacer'), remove);
                list.append(r);
            });
            const full = state.targets.length >= MAX_TARGETS;
            pickButton.disabled = full;
            clear.disabled = !state.targets.length;
        };
        pickButton.addEventListener('click', () => startPick(pickButton, (x, y) => {
            state.targets.push({ x, y });
            if (state.position !== 'targets') state.position = 'targets';
            save();
            refreshAll();
            render();
            list.scrollTop = list.scrollHeight;
            pickButton.focus({ preventScroll: true });
        }));
        clear.addEventListener('click', () => {
            state.targets = [];
            save();
            refreshAll();
            render();
            pickButton.focus({ preventScroll: true });
        });
        render();
    }

    async function startPick(button, onPick) {
        cancelPick();
        button.classList.add('listening');
        triggerWarn('pick-point');
        const unlisten = await listen('point-picked', ({ payload }) => {
            const done = pick;
            cancelPick();
            if (payload && done) done.onPick(payload[0], payload[1]);
        });
        pick = { button, unlisten, onPick };
        invoke('pick_point_start').catch(() => cancelPick());
    }

    function cancelPick() {
        if (!pick) return;
        pick.button.classList.remove('listening');
        pick.unlisten();
        pick = null;
        invoke('pick_point_cancel').catch(() => {});
    }

    // — Stop and start delay —

    function buildStop(body) {
        const mode = row();
        const clicks = numberField({ get: () => state.stopClicks, set: (v) => { state.stopClicks = v; }, min: 1, max: 100000000, unit: t('clicks'), label: t('Stop after this many clicks') });
        const time = numberField({ get: () => state.stopTime.value, set: (v) => { state.stopTime.value = v; }, min: 1, max: 99999, unit: '', label: t('Stop after this long') });
        const unit = segmented({
            options: Object.keys(TIME_UNITS).map((u) => [u, t(u)]),
            get: () => state.stopTime.unit,
            set: (v) => { state.stopTime.unit = v; },
            label: t('Time unit'),
        });
        const show = () => {
            clicks.node.hidden = state.stopMode !== 'clicks';
            time.node.hidden = state.stopMode !== 'time';
            unit.node.hidden = state.stopMode !== 'time';
        };
        const stopMode = segmented({
            options: [['never', t('Never')], ['clicks', t('After clicks')], ['time', t('After time')]],
            get: () => state.stopMode,
            set: (v) => { state.stopMode = v; },
            label: t('When to stop'),
            onChange: show,
        });
        mode.append(rowLabel(t('Stop')), stopMode.node, clicks.node, time.node, unit.node);
        show();
        const delay = row();
        delay.append(
            rowLabel(t('Start delay')),
            numberField({ get: () => state.startDelay, set: (v) => { state.startDelay = v; }, min: 0, max: 600000, unit: 'ms', label: t('Start delay, milliseconds') }).node,
            el('span', 'ac-hint', t('Waits this long after Start')),
        );
        const moves = row();
        moves.append(
            rowLabel(t('Stop if the mouse moves')),
            el('div', 'ac-spacer'),
            switchField({ get: () => state.stopOnMove, set: (v) => { state.stopOnMove = v; }, label: t('Stop if the mouse moves') }).node,
        );
        body.append(mode, delay, moves);
    }

    // — Apps —

    function buildApps(body) {
        const modeRow = row();
        const note = el('span', 'ac-hint');
        const updateNote = () => {
            note.textContent = t({
                all: 'Clicks everywhere.',
                only: 'Clicks only while one of these apps is in front.',
                except: 'Never clicks while one of these apps is in front.',
            }[state.appMode]);
            chips.classList.toggle('off', state.appMode === 'all');
        };
        modeRow.append(
            segmented({
                options: [['all', t('All apps')], ['only', t('Only in')], ['except', t('All except')]],
                get: () => state.appMode,
                set: (v) => { state.appMode = v; },
                label: t('Where it runs'),
                onChange: updateNote,
            }).node,
            note,
        );
        const chips = el('div', 'ac-chips');
        chips.setAttribute('role', 'list');
        chips.setAttribute('aria-label', t('Apps'));
        const addRow = row('ac-foot');
        const input = el('input', 'text-input');
        input.placeholder = t('App name, e.g. Photoshop.exe');
        input.maxLength = 100;
        input.spellcheck = false;
        input.autocomplete = 'off';
        input.setAttribute('aria-label', t('App name'));
        const addButton = el('button', 'small-button compact', t('Add'));
        addButton.type = 'button';
        const runningSelect = el('select', 'dropdown');
        const runningButton = el('button', 'small-button compact');
        runningButton.type = 'button';
        runningButton.append(codicon('list-selection'), t('Running apps'));
        runningButton.setAttribute('aria-label', t('Choose from running apps'));
        addRow.append(input, addButton, runningButton);
        body.append(modeRow, chips, addRow);

        const render = () => {
            chips.replaceChildren();
            if (!state.apps.length) {
                const none = el('span', 'ac-hint', t('No apps added yet.'));
                none.setAttribute('role', 'listitem');
                chips.append(none);
            }
            state.apps.forEach((name, index) => {
                const chip = el('span', 'ac-chip');
                chip.setAttribute('role', 'listitem');
                chip.append(userText(el('span', '', name)));
                const remove = el('button', 'remove-button');
                remove.type = 'button';
                remove.setAttribute('tooltip', t('Remove'));
                remove.setAttribute('aria-label', t('Remove {name}', { name }));
                remove.append(codicon('close'));
                remove.addEventListener('click', () => {
                    state.apps.splice(index, 1);
                    save();
                    refreshAll();
                    render();
                    input.focus({ preventScroll: true });
                });
                chip.append(remove);
                chips.append(chip);
            });
        };
        const addApp = (text) => {
            let app = text.trim().replace(/^.*[\\/]/, '');
            if (!app || state.apps.length >= MAX_APPS) return;
            if (!/\.exe$/i.test(app)) app += '.exe';
            if (state.apps.some((a) => a.toLowerCase() === app.toLowerCase())) return;
            state.apps.push(app);
            if (state.appMode === 'all') state.appMode = 'only';
            save();
            refreshAll();
            updateNote();
            render();
        };
        addButton.addEventListener('click', () => {
            addApp(input.value);
            input.value = '';
            input.focus({ preventScroll: true });
        });
        input.addEventListener('keydown', (e) => {
            if (e.key !== 'Enter') return;
            addApp(input.value);
            input.value = '';
        });
        // The apps with a window open now, in the app's own dropdown.
        initCustomDropdown(runningSelect, runningButton);
        runningButton.addEventListener('click', async () => {
            let apps = [];
            try {
                apps = await invoke('running_apps');
            } catch {
                // Shown as an empty list below.
            }
            runningSelect.replaceChildren();
            if (!apps.length) {
                const o = el('option', '', t('No other apps are open.'));
                o.disabled = true;
                runningSelect.append(o);
            }
            apps.forEach((app) => {
                const o = el('option', '', `${app.title.length > 22 ? `${app.title.slice(0, 21)}…` : app.title} (${app.exe})`);
                o.value = app.exe;
                runningSelect.append(o);
            });
            runningSelect.selectedIndex = -1;
        }, true);
        runningSelect.addEventListener('change', () => {
            if (runningSelect.value) addApp(runningSelect.value);
            runningSelect.selectedIndex = -1;
        });
        register({ select: runningSelect, refresh() {} });
        updateNote();
        render();
    }

    // ——— Toggle key and the global hotkey ———

    // The hotkey for the Auto Clicker tab's toggle key needs to work from
    // any app, so it's a real OS-level shortcut, only while it's useful:
    // while clicking (so Stop always works) or while this tab is on screen.
    // Otherwise it'd swallow that key everywhere.
    const ACCELERATOR_MODIFIERS = { Ctrl: 'Ctrl', Shift: 'Shift', Alt: 'Alt' };
    const ACCELERATOR_KEYS = {
        'Space': 'Space', 'Del': 'Delete', 'Backspace': 'Backspace', 'Enter': 'Enter', 'Tab': 'Tab', 'Caps Lock': 'CapsLock',
        'PgUp': 'PageUp', 'PgDn': 'PageDown', 'Home': 'Home', 'End': 'End', 'Insert': 'Insert', 'Up Arrow': 'ArrowUp',
        'Down Arrow': 'ArrowDown', 'Left Arrow': 'ArrowLeft', 'Right Arrow': 'ArrowRight', 'Comma': 'Comma', 'Period': 'Period',
        'Semicolon': 'Semicolon', 'Quote': 'Quote', 'Slash': 'Slash', 'Backslash': 'Backslash', '[': 'BracketLeft',
        ']': 'BracketRight', '-': 'Minus', '=': 'Equal', '`': 'Backquote',
    };

    function toAccelerator(display) {
        if (!display) return null;
        const parts = display.split(' + ');
        const main = parts[parts.length - 1];
        if (ACCELERATOR_MODIFIERS[main]) return null;
        const key = /^(F([1-9]|1[0-9]|2[0-4])|[A-Z]|[0-9])$/.test(main) ? main : ACCELERATOR_KEYS[main];
        if (!key) return null;
        return [...parts.slice(0, -1).map((p) => ACCELERATOR_MODIFIERS[p]).filter(Boolean), key].join('+');
    }

    let registered = null;
    const shouldBeGlobal = () => running || currentPanelId === 'autoclicker';

    async function syncGlobalHotkey() {
        if (!isTauri || !window.__TAURI__?.globalShortcut) return;
        const { register, unregister } = window.__TAURI__.globalShortcut;
        if (registered) {
            try {
                await unregister(registered);
            } catch (err) {
                console.error('Could not unregister the previous autoclicker hotkey:', err);
            }
            registered = null;
        }
        if (!shouldBeGlobal()) return;
        const accelerator = toAccelerator(state.toggleKey);
        if (!accelerator) return;
        const onEvent = (event) => {
            if (event.state === 'Pressed' && !listening) hotkeyToggle();
        };
        try {
            await register(accelerator, onEvent);
            registered = accelerator;
        } catch (err) {
            // A reload during development can leave the shortcut registered.
            try {
                await unregister(accelerator);
                await register(accelerator, onEvent);
                registered = accelerator;
            } catch (retryErr) {
                console.error('Could not register the autoclicker hotkey globally:', retryErr);
            }
        }
    }
    window.syncAcGlobalHotkey = syncGlobalHotkey;

    function setToggleKey(key) {
        if (key && state.inputs.some((i) => i.type === 'key' && i.key === key)) {
            triggerWarn('ac-toggle-action-key-conflict');
            return;
        }
        state.toggleKey = key;
        updateHint();
        syncGlobalHotkey();
    }

    function updateHint() {
        const hint = $('ac-hotkey-hint');
        hint.textContent = state.toggleKey || '';
        hint.style.display = state.toggleKey ? '' : 'none';
    }

    // Starting from a hotkey only works while this tab is the one on screen,
    // since starting from another tab would be hard to notice. Stopping
    // always works.
    function hotkeyToggle() {
        if (running) {
            stop();
            return;
        }
        if (currentPanelId !== 'autoclicker') return;
        start();
    }

    const typingTarget = (el) => el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.isContentEditable);
    document.addEventListener('keydown', (e) => {
        if (!state.toggleKey || listening || e.repeat) return;
        if (!running && typingTarget(e.target)) return;
        const pressed = MODS.includes(e.key)
            ? comboName([e.key])
            : comboName(MODS.filter((m) => e.getModifierState(m)), getKeyDisplayName(e));
        if (pressed !== state.toggleKey) return;
        e.preventDefault();
        // The global hotkey already fires for this key, even while fTools is focused.
        if (isTauri && registered) return;
        hotkeyToggle();
    });

    // ——— Running ———

    function buildConfig() {
        const s = state;
        return {
            inputs: s.inputs.map((i) => (i.type === 'mouse'
                ? { type: 'mouse', button: i.button, hold: i.hold } : { type: 'key', key: i.key, hold: i.hold })),
            burst: s.burst,
            burstGap: s.burstGap,
            intervalMs: s.intervalMs,
            randomPercent: s.randomPercent,
            randomMs: s.randomMs,
            pressMs: s.pressMs,
            pressRandom: s.pressRandom,
            sequence: s.sequence,
            startDelay: s.startDelay,
            stopClicks: s.stopMode === 'clicks' ? s.stopClicks : 0,
            stopMs: s.stopMode === 'time' ? timeMs(s.stopTime) : 0,
            stopOnMove: s.stopOnMove,
            targets: s.position === 'targets' ? s.targets : [],
            randomOrder: s.randomOrder,
            targetJitter: s.targetJitter,
            returnCursor: s.returnCursor,
            appMode: s.appMode,
            apps: s.apps,
        };
    }

    function setRunning(on) {
        running = on;
        const startButton = $('ac-start');
        startButton.classList.toggle('running', on);
        $('autoclicker').toggleAttribute('running', on);
        if (on && root.contains(document.activeElement)) document.activeElement.blur();
        root.inert = on;
        $('ac-start-label').textContent = t(on ? 'Stop' : 'Start');
        const icon = startButton.querySelector('i');
        icon.classList.toggle('icon-play', !on);
        icon.classList.toggle('icon-stop', on);
        $('ac-count').textContent = '';
        syncGlobalHotkey();
    }

    async function start() {
        if (running) return;
        if (!state.inputs.length) {
            triggerWarn('ac-no-actions');
            return;
        }
        if (state.inputs.some((i) => i.type === 'key' && !i.key)) {
            triggerWarn('ac-no-key-set');
            return;
        }
        if (state.position === 'targets' && !state.targets.length) {
            triggerWarn('ac-no-targets');
            return;
        }
        if (state.appMode === 'only' && !state.apps.length) {
            triggerWarn('ac-no-apps');
            return;
        }
        if (appSettings.closeOnFocusLoss) {
            triggerWarn('ac-close-on-focus-loss');
            return;
        }
        closeSheet();
        // Running state first, so a second press while the start is on its
        // way (or a stop right after it) lands on the right side of it.
        setRunning(true);
        try {
            await invoke('autoclicker_start', { config: buildConfig() });
        } catch (err) {
            setRunning(false);
            triggerWarn('ac-error', String(err?.message || err));
        }
    }

    function stop() {
        if (!running) return;
        invoke('autoclicker_stop').catch((err) => console.error('Could not stop the autoclicker:', err));
        setRunning(false);
    }

    $('ac-start').addEventListener('click', () => (running ? stop() : start()));

    listen('ac-progress', ({ payload }) => {
        if (running) $('ac-count').textContent = t('{n} clicks', { n: Number(payload).toLocaleString() });
    });
    listen('ac-finished', ({ payload }) => {
        const wasRunning = running;
        if (wasRunning) setRunning(false);
        // Only a run that ended by itself is worth saying anything about.
        if (!wasRunning) return;
        if (payload?.reason === 'moved') triggerWarn('ac-moved');
        else if (payload?.reason === 'limit') triggerWarn('ac-finished');
    });

    listen('input-blocked', ({ payload }) => {
        const app = String(payload || '').replace(/\.exe$/i, '');
        triggerWarn('input-blocked', app ? t('{app} runs as admin: run fTools as admin to click in it!', { app }) : null);
    });

    async function resetSettings() {
        const choice = await showDialog({
            title: t('Reset the Auto Clicker?'),
            message: t('Every Auto Clicker setting goes back to how it started.'),
            buttons: [
                { label: t('Reset'), value: 'reset', featured: true },
                { label: t('Cancel'), value: 'cancel', focus: true },
            ],
        });
        if (choice !== 'reset') return;
        const tab = state.tab;
        state = { ...defaults(), tab };
        changed();
        updateHint();
        syncGlobalHotkey();
    }

    // ——— Start ———

    mainView.append(header(), basicPanel, advancedPanel);
    buildBasic();
    buildAdvanced();
    showTab();
    updateHint();
    $('ac-start-label').textContent = t('Start');

    // Rows and values are pieced together from translated parts, so they
    // are rebuilt in the new language.
    window.addEventListener('ftools-language', () => {
        if (sheetName) closeSheet();
        live.clear();
        mainView.replaceChildren();
        basicPanel.replaceChildren();
        advancedPanel.replaceChildren();
        mainView.append(header(), basicPanel, advancedPanel);
        buildBasic();
        buildAdvanced();
        showTab();
        $('ac-start-label').textContent = t(running ? 'Stop' : 'Start');
    });

    // Opening the tab registers the hotkey; the tab may already be open.
    syncGlobalHotkey();
})();
