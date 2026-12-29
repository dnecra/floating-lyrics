import { LyricsSync } from '#lyrics/lyrics-sync.svelte';
import type { LyricsPush } from '#lyrics/lyrics-sync.svelte';
import { seedFromPixels } from '#lyrics/theme.svelte';

type Status = 'connecting' | 'open' | 'closed';

/**
 * Everything the song card and the colour theme show for one song, resolved together. The server
 * sends a song in pieces (the title first, the album or the cover a moment later) and the cover
 * colour takes a while to compute; showing each piece as it lands makes the card change several
 * times, and leaves the old song's colour on the new song. So the pieces are collected here and
 * published as one unit once they have settled.
 */
export type Presented = {
	/** Goes up only for a new card, so in-place refinements (album, cover) do not animate. */
	card: number;
	songId: number;
	title: string;
	artist: string;
	album: string;
	/** Cover URL as requested (identity of the card), whether or not it loaded. */
	cover: string;
	/** The cover decoded in time: only then may it be drawn. */
	coverOk: boolean;
	/** Theme seed of this cover; null: no cover or a greyscale one. */
	seed: number | null;
};
const NOTHING: Presented = { card: 0, songId: 0, title: '', artist: '', album: '', cover: '', coverOk: false, seed: null };

const QUIET_MS = 450; // a new song is published once its metadata stopped changing for this long
// Even a complete set of metadata can be half old: some players send the new title with the
// previous artist or cover for a moment. The server already holds track switches for 600–750 ms,
// so a brief quiet window here batches back-to-back updates without making skips feel sluggish.
const COMPLETE_QUIET_MS = 120;
// A skip in the middle of a song can report the new id while the title is still the old one, with
// another artist, album or cover. That mix is held back, so the old song does not slide in again.
const STALE_TITLE_MS = 1500;
const MAX_SETTLE_MS = 1500; // ...but never later than this after the first piece arrived
// Players often announce the title and artist first and the artwork a moment later (the SMTC
// source re-reads the thumbnail on every poll for exactly that reason). A song whose cover URL
// has not shown up yet is held for this long, measured from the first piece. Only a song that
// really has no artwork ever pays the full wait (the old card simply stays until then).
const COVER_APPEAR_MS = 4000;
// Once the cover URL is known the card waits for the image itself: a proxied cover can need a
// few seconds (the server proxy allows 10 s upstream). Only a cover that is still not here after
// this long is published without it and joins in place when it loads. A cover that fails
// outright (not just slow) does not wait: it resolves to "not ok" as soon as the failure is known.
const COVER_WAIT_MS = 8000;
const COVER_RETRY_MS = 300; // a failed cover load is tried once more after this pause

const wait = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
function remember<T>(map: Map<string, T>, key: string, value: T): T {
	map.set(key, value);
	if (map.size > 8) map.delete(map.keys().next().value!);
	return value;
}

/** One load + decode attempt per round; a remote cover gets a second try, since a proxy fetch can fail once and work the next time. */
async function loadAndDecode(src: string): Promise<boolean> {
	const attempts = src.startsWith('data:') ? 1 : 2; // a data URL does not fail transiently
	for (let attempt = 1; attempt <= attempts; attempt++) {
		const image = new Image();
		image.src = src;
		try {
			await image.decode();
			return true;
		} catch {
			if (attempt < attempts) await wait(COVER_RETRY_MS);
		}
	}
	return false;
}

const decoded = new Map<string, Promise<boolean>>();
/**
 * Loads and decodes a cover, so drawing it later is instant. Shared per URL, but only a success
 * is remembered: a cover that failed once must be tried again the next time the song plays
 * instead of showing the placeholder until the entry is evicted.
 */
function decodeCover(src: string): Promise<boolean> {
	if (!src) return Promise.resolve(false);
	const known = decoded.get(src);
	if (known) return known;
	const loading = loadAndDecode(src);
	void loading.then((ok) => {
		if (!ok && decoded.get(src) === loading) decoded.delete(src);
	});
	return remember(decoded, src, loading);
}

const seeds = new Map<string, Promise<number | null>>();
/** The theme seed of a cover. Shared per URL; any failure just means no seed. */
function sampleSeed(src: string): Promise<number | null> {
	if (!src) return Promise.resolve(null);
	const known = seeds.get(src);
	if (known) return known;
	const sampling = new Promise<number | null>((resolve) => {
		// a failure means "no seed this time", not "no seed ever": forget it so the next try can work
		const fail = () => {
			seeds.delete(src);
			resolve(null);
		};
		const image = new Image();
		image.crossOrigin = 'anonymous';
		image.onerror = fail;
		image.onload = async () => {
			try {
				const canvas = document.createElement('canvas');
				canvas.width = canvas.height = 64;
				const context = canvas.getContext('2d', { willReadFrequently: true });
				if (!context) return fail();
				const side = Math.min(image.naturalWidth, image.naturalHeight);
				context.drawImage(image, (image.naturalWidth - side) / 2, (image.naturalHeight - side) / 2, side, side, 0, 0, 64, 64);
				resolve(await seedFromPixels(context.getImageData(0, 0, 64, 64).data));
			} catch {
				fail();
			}
		};
		image.src = src;
	});
	return remember(seeds, src, sampling);
}

type ServerMessage = { type?: string; data?: unknown };

/** The lyrics server this page talks to. `?server=` wins, then the build env. */
function baseUrl(): URL {
	if (typeof window === 'undefined') return new URL('http://localhost');
	const env = (import.meta as ImportMeta & { env?: Record<string, string | undefined> }).env;
	const override =
		new URLSearchParams(window.location.search).get('server') ?? env?.VITE_LYRICS_SERVER ?? '';
	return override ? new URL(override, window.location.href) : new URL(window.location.origin);
}

function wsUrl(): string {
	const url = new URL('/ws', baseUrl());
	url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
	return url.toString();
}

/**
 * Live connection to the lyrics server: song + playback state over `/ws`,
 * lyrics over `/api/v1/lyrics`. The playback clock and lyrics state live in
 * the shared `LyricsSync`; this class owns the socket, the cover theme seed
 * and the debug panel bookkeeping.
 */
class LyricsConnection {
	status = $state<Status>('connecting');
	/**
	 * True once this socket has told us the playback state (playing or paused). Before that the
	 * sync's `paused` is only its default, so the page must not act on it.
	 */
	playbackKnown = $state(false);
	/**
	 * True once the server has sent its initial WebSocket greeting (e.g. `song_updated`
	 * and/or `translation_exclusions_updated`), so the page knows whether any media is
	 * currently playing on SMTC.
	 */
	greetingReceived = $state(false);
	/** The song as the card shows it, published as one settled unit (see `Presented`). */
	presented = $state.raw<Presented>(NOTHING);
	/** Theme color taken from the presented cover, used by the dynamic theme: it changes with the card. */
	get coverSeed(): number | null {
		return this.presented.seed;
	}
	/** Bumped on every song change so the stage can be rebuilt. */
	songId = $state(0);
	/** Diagnostics for the debug panel. */
	debug = $state({
		url: '',
		retries: 0,
		messages: 0,
		lastType: '',
		lastAt: 0,
		sampleAgeMs: null as number | null,
		driftMs: null as number | null,
		fetch: 'not requested',
		log: [] as string[]
	});

	#sync = new LyricsSync({
		baseUrl,
		onSong: (song, changed) => {
			if (changed) this.songId++;
			this.#metadataChanged();
		},
		onFetch: (status) => (this.debug.fetch = status),
		onLog: (text) => this.log(text),
		onSample: (sampleAgeMs, driftMs) => {
			this.debug.sampleAgeMs = sampleAgeMs;
			this.debug.driftMs = driftMs;
		}
	});

	get song() {
		return this.#sync.song;
	}

	get lines() {
		return this.#sync.lines;
	}

	get active() {
		return this.#sync.active;
	}

	/** False until the playback position of a newly changed song can be trusted (see LyricsSync). */
	get positionSettled() {
		return this.#sync.positionSettled;
	}

	/** performance.now() of the last song change, for pause-hide decisions. */
	get lastSongChangeAt() {
		return this.#sync.lastSongChangeAt;
	}

	get elapsed() {
		return this.#sync.elapsed;
	}

	get duration() {
		return this.#sync.duration;
	}

	get paused() {
		return this.#sync.paused;
	}

	get lyricsState() {
		return this.#sync.state;
	}

	/** Where the current lyrics came from (cache/provider/candidate counts). */
	get fetchInfo() {
		return this.#sync.fetchInfo;
	}

	/** Cycles to the next alternative lyrics version. */
	nextCandidate(): Promise<void> {
		return this.#sync.nextCandidate();
	}

	/** The wrapper started a candidate switch (tray action): show the loader. */
	markCandidatePending(pending: boolean): void {
		this.#sync.markCandidatePending(pending);
	}

	log(text: string): void {
		const time = new Date().toLocaleTimeString('en-GB');
		this.debug.log = [`${time} ${text}`, ...this.debug.log].slice(0, 30);
	}

	#socket: WebSocket | null = null;
	#retry: ReturnType<typeof setTimeout> | undefined;
	#attempt = 0;
	#stopped = true;
	#quiet: ReturnType<typeof setTimeout> | undefined;
	#latest: Omit<Presented, 'card' | 'coverOk' | 'seed'> = NOTHING;
	#latestKey = '';
	#settleStart = 0;
	/** The last cover URL seen for a track, so a poll that reports no artwork cannot take it away. */
	#lastCover: { title: string; artist: string; url: string } | null = null;

	/** Album cover URL: data URLs pass through, remote ones go via the server proxy. */
	get coverSrc(): string {
		const raw = (this.song?.imageSrc ?? '').trim();
		if (!raw) return '';
		if (raw.startsWith('data:')) return raw;
		const absolute = raw.startsWith('//')
			? `https:${raw}`
			: raw.startsWith('http')
				? raw
				: '';
		if (!absolute) return '';
		return new URL(
			`/api/v1/image-proxy?url=${encodeURIComponent(absolute)}`,
			baseUrl()
		).toString();
	}

	/** Connects and returns a cleanup function (for `onMount`). */
	connect(): () => void {
		if (typeof window === 'undefined') return () => {};
		this.#stopped = false;
		if (!this.#socket) this.#open();
		document.addEventListener('visibilitychange', this.#wake);
		return () => this.disconnect();
	}

	disconnect(): void {
		this.#stopped = true;
		clearTimeout(this.#quiet);
		clearTimeout(this.#retry);
		this.#retry = undefined;
		const socket = this.#socket;
		this.#socket = null;
		socket?.close();
		this.#sync.onSocketClosed();
		this.#sync.cancelPending();
		document.removeEventListener('visibilitychange', this.#wake);
		this.status = 'closed';
	}

	#open(): void {
		this.status = 'connecting';
		this.playbackKnown = false;
		this.greetingReceived = false;
		this.debug.url = wsUrl();
		const socket = new WebSocket(this.debug.url);
		this.#socket = socket;

		socket.onopen = () => {
			if (this.#socket !== socket) return;
			this.status = 'open';
			this.#attempt = 0;
			this.debug.retries = 0;
			this.log('socket open');
		};
		socket.onmessage = (event) => {
			if (typeof event.data === 'string') this.#receive(event.data);
		};
		socket.onclose = (event) => {
			if (this.#socket !== socket) return;
			this.log(`socket closed ${event.code} ${event.reason}`);
			this.#socket = null;
			this.status = 'closed';
			this.#sync.onSocketClosed();
			this.#scheduleReconnect();
		};
		socket.onerror = () => socket.close();
	}

	#scheduleReconnect(): void {
		if (this.#stopped) return;
		const delay = Math.min(1000 * 2 ** Math.min(this.#attempt, 4), 15000);
		this.#attempt++;
		this.debug.retries = this.#attempt;
		clearTimeout(this.#retry);
		this.#retry = setTimeout(() => this.#open(), delay);
	}

	#receive(raw: string): void {
		let message: ServerMessage;
		try {
			message = JSON.parse(raw) as ServerMessage;
		} catch {
			this.log(`bad JSON: ${raw.slice(0, 60)}`);
			return;
		}
		this.debug.messages++;
		this.debug.lastType = message.type ?? '(none)';
		this.debug.lastAt = Date.now();
		switch (message.type) {
			case 'song_updated':
			case 'playback_updated':
				this.#sync.applySong(message.data);
				this.playbackKnown = true;
				break;
			case 'song_progress':
				this.#sync.applyProgress(message.data);
				this.playbackKnown = true;
				break;
			case 'lyrics_updated':
				this.#sync.handleLyricsPush(message.data as LyricsPush | undefined);
				break;
			case 'translation_exclusions_updated':
				this.greetingReceived = true;
				break;
			default:
				break;
		}
	}

	/**
	 * Called after every song/playback message. Playback ticks change nothing here; a real change
	 * of the song's data restarts a short quiet period, and the song is published when it ends.
	 */
	#metadataChanged(): void {
		const song = this.song;
		const title = song?.title ?? '';
		const artist = song?.artist ?? '';
		// The player re-reports the artwork on every poll and now and then reports none for a moment.
		// That must not take a cover away from the track that has it (the card would flash the
		// placeholder and the theme colour would drop to white and back): within one track the last
		// known cover stays until a different one is reported.
		let cover = this.coverSrc;
		if (cover) this.#lastCover = { title, artist, url: cover };
		else if (title && this.#lastCover?.title === title && this.#lastCover.artist === artist) cover = this.#lastCover.url;
		const latest = { songId: this.songId, title, artist, album: song?.album ?? '', cover };
		const key = JSON.stringify(latest);
		if (key === this.#latestKey) return;
		this.#latest = latest;
		this.#latestKey = key;

		// Same track: this is no new card. The text lines go in place at once, a different cover is
		// decoded first and then joins in place, and whatever waited to be published is obsolete.
		// Only a new title makes a new card (and so a slide). The song id is a hash that includes the
		// album, so an album arriving a moment after the title gives the same track a new id: that is
		// still the same card, not a second slide.
		const shown = this.presented;
		const sameTrack =
			latest.title === shown.title &&
			(latest.songId === shown.songId || (!!shown.title && latest.artist === shown.artist));
		if (sameTrack) {
			clearTimeout(this.#quiet);
			this.#settleStart = 0;
			this.presented = { ...shown, songId: latest.songId, artist: latest.artist, album: latest.album };
			if (latest.cover !== shown.cover) void this.#refineCover(latest.cover);
			return;
		}

		const now = performance.now();
		if (!this.#settleStart) this.#settleStart = now;
		const sinceFirst = now - this.#settleStart;
		let delay: number;
		if (!latest.cover) {
			// No cover URL yet: do not publish a card with the placeholder icon and swap the real
			// cover in later. Hold the song; the cover arriving is a new piece of metadata that
			// comes back through here with a URL, and the deadline below covers a song that has none.
			delay = Math.max(0, COVER_APPEAR_MS - sinceFirst);
		} else {
			const complete = latest.title && latest.artist && latest.album;
			delay = complete ? COMPLETE_QUIET_MS : Math.min(QUIET_MS, Math.max(0, MAX_SETTLE_MS - sinceFirst));
		}
		if (latest.title && latest.title === shown.title) delay = Math.max(delay, STALE_TITLE_MS);
		clearTimeout(this.#quiet);
		this.#quiet = setTimeout(() => void this.#publish(key), delay);
	}

	async #publish(key: string): Promise<void> {
		const latest = this.#latest;
		// Wait for the cover and its colour to be completely loaded before the song goes out, so the
		// card and the dynamic theme appear together. A failed cover resolves at once; only a cover
		// that is merely slow runs into COVER_WAIT_MS.
		const loading = Promise.all([decodeCover(latest.cover), sampleSeed(latest.cover)]);
		const settled = await Promise.race([loading, wait(COVER_WAIT_MS).then(() => undefined)]);
		if (key !== this.#latestKey) return; // newer data arrived meanwhile: its own timer publishes it
		const since = Math.round(performance.now() - this.#settleStart);
		this.#settleStart = 0;
		// A colour that is not known yet keeps the previous one: going through white on the way
		// to the real colour would be a second, needless colour change.
		const [coverOk, seed] = settled ?? [false, this.presented.seed];
		this.presented = { ...latest, card: this.presented.card + 1, coverOk, seed };
		// why the placeholder shows, if it does: no cover URL came, the image failed, or it is still loading
		const coverState = !settled ? 'late' : coverOk ? 'ready' : latest.cover ? 'failed' : 'none';
		this.log(`song ${latest.songId} presented after ${since}ms, cover ${coverState}, seed ${seed?.toString(16) ?? '-'}`);
		if (!settled) void this.#refineCover(latest.cover); // joins in place when it arrives
	}

	/** Decodes a cover and its colour, then applies them to the presented card in place (no slide). */
	async #refineCover(cover: string): Promise<void> {
		const [coverOk, seed] = await Promise.all([decodeCover(cover), sampleSeed(cover)]);
		const now = this.presented;
		const latest = this.#latest;
		// stale: another cover was asked for since, or the card is another song's
		if (latest.cover !== cover || now.songId !== latest.songId || now.title !== latest.title) return;
		if (now.cover === cover && now.coverOk === coverOk && now.seed === seed) return;
		// a cover that is showing is never replaced by one that did not load
		if (now.coverOk && !coverOk) {
			this.log('cover refinement skipped: the new one did not load');
			return;
		}
		this.presented = { ...now, cover, coverOk, seed };
		this.log(`cover refined in place, seed ${seed?.toString(16) ?? '-'}`);
	}

	// timers are slowed down in hidden tabs: catch up as soon as the page is seen again
	#wake = (): void => this.#sync.wake();
}

export const server = new LyricsConnection();
