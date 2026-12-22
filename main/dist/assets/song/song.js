// Song Identifier tab. Picks what to listen to (one app, the whole PC or the
// microphone) and shows the song. The listening and the lookup happen on the
// Rust side (src-tauri/src/song.rs).
(function () {
    const isTauri = '__TAURI_INTERNALS__' in window;
    const invoke = (cmd, args) => (isTauri
        ? window.__TAURI__.core.invoke(cmd, args)
        : Promise.reject(new Error(t('The Song Identifier needs the fTools app.'))));
    const $ = (id) => document.getElementById(id);

    const STORE = 'ftools:song-settings';
    const HINTS = { pc: 'Anything playing on this PC.', mic: 'Music playing around you.' };
    const IDLE = 'Play some music, then press Identify.';

    const sourceButtons = Array.from($('song-source').querySelectorAll('button'));
    const appSelect = $('song-app');
    const bars = Array.from($('song-bars').children);

    // ——— Settings ———

    function load() {
        const fallback = { source: 'app', app: null };
        try {
            const saved = JSON.parse(localStorage.getItem(STORE) || '{}');
            const app = typeof saved.app?.exe === 'string' && saved.app.exe
                ? { exe: saved.app.exe, name: String(saved.app.name || saved.app.exe) } : null;
            return { source: ['app', 'pc', 'mic'].includes(saved.source) ? saved.source : fallback.source, app };
        } catch (err) {
            console.error('Could not load song settings:', err);
            return fallback;
        }
    }
    function save() {
        try {
            localStorage.setItem(STORE, JSON.stringify(state));
        } catch (err) {
            console.error('Could not save song settings:', err);
        }
    }
    const state = load();

    // ——— What to listen to ———

    function showSource() {
        sourceButtons.forEach((button) => {
            const on = button.dataset.source === state.source;
            button.classList.toggle('selected', on);
            button.setAttribute('aria-checked', String(on));
            button.tabIndex = on ? 0 : -1;
        });
        $('song-app-wrap').hidden = state.source !== 'app';
        $('song-hint').hidden = state.source === 'app';
        $('song-hint').textContent = state.source === 'app' ? '' : t(HINTS[state.source]);
    }

    function setSource(source) {
        state.source = source;
        save();
        showSource();
        if (source === 'app') refreshApps();
    }

    sourceButtons.forEach((button, index) => {
        button.addEventListener('click', () => setSource(button.dataset.source));
        button.addEventListener('keydown', (e) => {
            const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
            if (!step) return;
            e.preventDefault();
            const next = sourceButtons[(index + step + sourceButtons.length) % sourceButtons.length];
            setSource(next.dataset.source);
            next.focus({ focusVisible: true });
        });
    });

    let apps = [];

    function option(text, value, header) {
        const node = document.createElement('option');
        node.textContent = text;
        node.value = value;
        if (header) {
            node.dataset.header = '';
            node.disabled = true;
        }
        return node;
    }

    function renderApps() {
        const list = [...apps];
        const isChosen = (app) => app.exe.toLowerCase() === state.app?.exe.toLowerCase();
        // The chosen app stays in the list while it's closed.
        if (state.app && !list.some(isChosen)) list.push({ ...state.app, playing: false });
        const playing = list.filter((app) => app.playing);
        const quiet = list.filter((app) => !app.playing);
        const nodes = [];
        if (!state.app) {
            const placeholder = option(t(list.length ? 'Choose an app' : 'No other apps are open.'), '');
            placeholder.disabled = true;
            nodes.push(placeholder);
        }
        if (playing.length) nodes.push(option(t('Playing now'), '-playing', true), ...playing.map((app) => option(app.name, app.exe)));
        if (quiet.length) {
            if (playing.length) nodes.push(option(t('Other apps'), '-other', true));
            nodes.push(...quiet.map((app) => option(app.name, app.exe)));
        }
        appSelect.replaceChildren(...nodes);
        appSelect.value = list.find(isChosen)?.exe ?? '';
        appSelect.__dropdownSync?.();
    }

    let refreshing = false;
    async function refreshApps() {
        if (refreshing || !isTauri) return;
        refreshing = true;
        try {
            apps = await invoke('song_apps');
            // The first time, start with an app that's playing.
            if (!state.app) {
                const first = apps.find((app) => app.playing);
                if (first) state.app = { exe: first.exe, name: first.name };
            }
            renderApps();
        } catch (err) {
            console.error('Could not list the apps:', err);
        } finally {
            refreshing = false;
        }
    }

    appSelect.addEventListener('change', () => {
        const app = apps.find((a) => a.exe === appSelect.value);
        if (!app) return;
        state.app = { exe: app.exe, name: app.name };
        save();
    });

    // Kept fresh ahead of the list being opened: when the tab or the window
    // comes up, and when the pointer or the keyboard gets to the list.
    const refreshIfShown = () => {
        if (currentPanelId === 'songidentifier' && state.source === 'app' && !running) refreshApps();
    };
    $('t-songidentifier').addEventListener('click', refreshIfShown);
    window.addEventListener('focus', refreshIfShown);
    $('song-app-wrap').addEventListener('pointerenter', refreshIfShown);
    $('song-app-wrap').addEventListener('focusin', refreshIfShown);

    // ——— The card ———

    let song = null;

    function announce(text) {
        const live = $('song-live');
        live.textContent = '';
        setTimeout(() => { live.textContent = text; }, 50);
    }

    function showMessage(key, listening = false) {
        song = null;
        $('song-result').hidden = true;
        $('song-message').hidden = false;
        $('song-card').classList.toggle('listening', listening);
        $('song-message-text').textContent = t(key);
    }

    function showSong(found) {
        song = found;
        $('song-card').classList.remove('listening');
        $('song-message').hidden = true;
        $('song-result').hidden = false;
        $('song-title').textContent = found.title;
        $('song-artist').textContent = found.artist;
        $('song-album').textContent = [found.album, found.year].filter(Boolean).join(' · ');
        const cover = $('song-cover');
        cover.hidden = !found.cover;
        if (found.cover) cover.src = found.cover;
        else cover.removeAttribute('src');
        $('song-open').hidden = !found.url;
        announce(songName());
    }

    const songName = () => (song.artist ? t('{title} by {artist}', { title: song.title, artist: song.artist }) : song.title);

    $('song-copy').addEventListener('click', () => {
        if (song) doCopyValid([song.artist, song.title].filter(Boolean).join(' - '));
    });
    $('song-open').addEventListener('click', () => {
        if (song?.url) invoke('song_open', { url: song.url }).catch((err) => triggerWarn('song-error', String(err?.message || err)));
    });

    // ——— Listening ———

    let running = false;
    // Tells a listen that was stopped from the one started after it.
    let run = 0;

    function setRunning(on) {
        running = on;
        const button = $('song-start');
        button.classList.toggle('running', on);
        $('song-bar').inert = on;
        $('song-start-label').textContent = t(on ? 'Stop' : 'Identify');
        const icon = button.querySelector('i');
        icon.classList.toggle('icon-play', !on);
        icon.classList.toggle('icon-stop', on);
        bars.forEach((bar) => { bar.style.height = ''; });
    }

    async function start() {
        if (state.source === 'app' && !state.app) {
            triggerWarn('song-no-app');
            return;
        }
        const id = ++run;
        loudest = 0;
        setRunning(true);
        showMessage('Waiting for sound...', true);
        try {
            const result = await invoke('song_identify', { source: state.source, exe: state.app?.exe ?? null });
            if (id !== run) return;
            if (result.status === 'match') {
                showSong(result.song);
            } else {
                const message = { unknown: 'No match. Try another part of the song.', silent: 'Nothing is playing.' }[result.status] || IDLE;
                showMessage(message);
                announce(t(message));
            }
        } catch (err) {
            if (id !== run) return;
            showMessage(IDLE);
            triggerWarn('song-error', t(String(err?.message || err)));
        }
        setRunning(false);
    }

    function stop() {
        run++;
        invoke('song_stop').catch((err) => console.error('Could not stop listening:', err));
        setRunning(false);
        showMessage(IDLE);
    }

    $('song-start').addEventListener('click', () => (running ? stop() : start()));

    let loudest = 0;
    if (isTauri) {
        window.__TAURI__.event.listen('song-level', ({ payload }) => {
            if (!running) return;
            const level = Number(payload) || 0;
            if (level > 0.0005) $('song-message-text').textContent = t('Listening...');
            // Against the loudest of the last few seconds, so quiet music moves them too.
            loudest = Math.max(loudest * 0.98, level, 0.002);
            const height = level / loudest;
            bars.forEach((bar, i) => {
                const reach = [0.5, 0.8, 1, 0.8, 0.5][i] * (0.6 + Math.random() * 0.4);
                bar.style.height = `${Math.round(4 + 28 * height * reach)}px`;
            });
        });
    }

    // ——— Start ———

    showSource();
    renderApps();
    showMessage(IDLE);
    $('song-start-label').textContent = t('Identify');
    if (state.source === 'app') refreshApps();

    window.addEventListener('ftools-language', () => {
        showSource();
        renderApps();
        $('song-start-label').textContent = t(running ? 'Stop' : 'Identify');
        if (!song) showMessage(running ? 'Waiting for sound...' : IDLE, running);
    });
})();
