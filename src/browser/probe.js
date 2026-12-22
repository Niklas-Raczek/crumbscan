// Runs in every page and every frame before any script of the website. It notes which script
// sets a cookie or stores something, and which one reads out properties of the device. It
// only passes on names, never values, and changes nothing about what the functions do.
(() => {
    const send = globalThis.crumbscanReport;
    delete globalThis.crumbscanReport;
    if (typeof send !== 'function') return;

    const { apply, construct } = Reflect;
    const { stringify } = JSON;
    const MAX_CALLS = 20; // per name; after that, finding out the caller would only cost time
    const MAX_REPORTS = 500;
    const calls = new Map();
    const reported = new Set();
    // For example "https://example.com", also inside of frames without an address of their own
    const { origin } = globalThis;
    const host = origin.replace(/^.*:\/\/|:\d+$/g, '');

    // The files that led to this call, the innermost one first. "page" stands for a script
    // inside of the page itself.
    const callers = () => {
        const limit = Error.stackTraceLimit;
        Error.stackTraceLimit = 30;
        const stack = String(new Error().stack);
        Error.stackTraceLimit = limit;
        const own = location.href.split('#')[0];
        const files = [];
        for (const [, url] of stack.matchAll(/(https?:\/\/[^\s()]+?):\d+:\d+/g)) {
            const file = self === top && url.split('#')[0] === own ? 'page' : url.slice(0, 2000);
            if (file !== files.at(-1) && files.length < 5) files.push(file);
        }
        return files;
    };

    const report = (kind, name, extra) => {
        name = String(name).slice(0, 300);
        const key = `${kind} ${name}`;
        const count = (calls.get(key) ?? 0) + 1;
        calls.set(key, count);
        if (count > MAX_CALLS || reported.size >= MAX_REPORTS) return;
        const message = stringify({ kind, name, stack: callers(), ...extra });
        if (reported.has(message)) return;
        reported.add(message);
        send(message);
    };

    // Whatever goes wrong here must not disturb the website.
    const quietly = (note) => (...args) => {
        try { note(...args); } catch { /* not worth mentioning */ }
    };
    const watched = (original, note) => new Proxy(original, {
        apply(target, self, args) {
            note(self, args);
            return apply(target, self, args);
        },
    });
    const watch = (owner, name, note) => {
        const descriptor = owner && Object.getOwnPropertyDescriptor(owner, name);
        if (typeof descriptor?.value !== 'function') return;
        descriptor.value = watched(descriptor.value, quietly(note));
        Object.defineProperty(owner, name, descriptor);
    };

    // Who sets which cookie?
    const cookie = Object.getOwnPropertyDescriptor(Document.prototype, 'cookie');
    cookie.set = watched(cookie.set, quietly((self, [text]) => {
        report('cookie', String(text).split('=')[0].trim(), { host });
    }));
    Object.defineProperty(Document.prototype, 'cookie', cookie);
    watch(globalThis.CookieStore?.prototype, 'set', (self, [options]) => {
        report('cookie', options?.name ?? options, { host });
    });

    // Who stores what?
    watch(Storage.prototype, 'setItem', (self, [name]) => {
        const store = self === sessionStorage ? 'session_storage' : 'local_storage';
        report(store, name, { origin });
    });
    watch(IDBFactory.prototype, 'open', (self, [name]) => {
        report('indexed_db', name, { origin });
    });

    // Who asks the device for properties that can identify it?
    const spy = (type, names, isRelevant = () => true) => {
        for (const name of names) {
            watch(globalThis[type]?.prototype, name, (self, args) => {
                if (isRelevant(args)) report('api', `${type}.${name}`);
            });
        }
    };
    spy('HTMLCanvasElement', ['toDataURL', 'toBlob']);
    spy('CanvasRenderingContext2D', ['getImageData']);
    spy('OffscreenCanvas', ['convertToBlob']);
    // Name and manufacturer of the graphics card
    const isGraphicsCard = ([parameter]) => parameter === 0x9245 || parameter === 0x9246;
    spy('WebGLRenderingContext', ['getParameter'], isGraphicsCard);
    spy('WebGL2RenderingContext', ['getParameter'], isGraphicsCard);
    spy('OfflineAudioContext', ['startRendering']);
    spy('MediaDevices', ['enumerateDevices', 'getUserMedia']);
    spy('Geolocation', ['getCurrentPosition', 'watchPosition']);
    spy('NavigatorUAData', ['getHighEntropyValues']);
    spy('SpeechSynthesis', ['getVoices']);
    spy('Keyboard', ['getLayoutMap']);
    spy('Navigator', ['getBattery', 'requestMIDIAccess']);
    watch(globalThis, 'queryLocalFonts', () => report('api', 'Window.queryLocalFonts'));

    // WebRTC can reveal local addresses and contacts servers no request tells us about.
    const peer = Object.getOwnPropertyDescriptor(globalThis, 'RTCPeerConnection');
    if (peer) {
        const note = quietly(([settings]) => {
            report('api', 'RTCPeerConnection');
            for (const server of settings?.iceServers ?? []) {
                for (const url of [server.urls ?? server.url].flat()) report('peer', url);
            }
        });
        peer.value = new Proxy(peer.value, {
            construct(target, args, type) {
                note(args);
                return construct(target, args, type);
            },
        });
        Object.defineProperty(globalThis, 'RTCPeerConnection', peer);
        if ('webkitRTCPeerConnection' in globalThis) {
            Object.defineProperty(globalThis, 'webkitRTCPeerConnection', peer);
        }
    }
})();
