import { lyricsToLines } from './lrc';
import { LYRICS_RETRY_DELAYS_MS, nextTickDelay, POSITION_SETTLE_MS, resolveActive } from './timing';
import type { Line, SongData } from './types';

/** A position this far behind our clock (seconds) on pause is stale, not a seek. */
const PAUSE_STALE_MAX_S = 10;

export type LyricsState = 'idle' | 'loading' | 'ready' | 'missing';

/** Where the current lyrics came from and how the request is doing. */
export type LyricsFetchInfo = {
	state: 'idle' | 'pending' | 'done' | 'failed' | 'pushed';
	/** Provider that served the lyrics (lrc.red, lrclib, ...). */
	provider: string;
	/** true: served from the lyrics cache, false: fetched from a provider, null: unknown. */
	cached: boolean | null;
	http: string;
	ms: number | null;
	/** Retry round after a network/server failure. */
	retry: number;
	retryMax: number;
	candidateOffset: number | null;
	totalCandidates: number | null;
	/** A candidate switch is in flight. */
	candidatePending: boolean;
	matchedCandidate: string;
	/** How many alternative lyric versions have been applied for this song. */
	cycle: number;
	/** Bumped on every change so the UI can react to (and flash) updates. */
	revision: number;
};

/** `lyrics_updated` push payload; candidate selections add the counts. */
export type LyricsPush = {
	videoId?: string;
	lyrics?: unknown;
	provider?: string;
	matchedCandidate?: string | null;
	candidateOffset?: number;
	totalCandidates?: number;
};

const EMPTY_FETCH_INFO: LyricsFetchInfo = {
	state: 'idle',
	provider: '',
	cached: null,
	http: '',
	ms: null,
	retry: 0,
	retryMax: LYRICS_RETRY_DELAYS_MS.length,
	candidateOffset: null,
	totalCandidates: null,
	candidatePending: false,
	matchedCandidate: '',
	cycle: 0,
	revision: 0
};

export type LyricsSyncOptions = {
	/** Origin of the lyrics API. Defaults to the current page origin. */
	baseUrl?: () => URL;
	/** Languages the app excludes from translation, sent on every fetch. */
	excludedLanguages?: () => string[];
	/** Called after a song update is applied; `changed` means a new video id. */
	onSong?: (song: SongData, changed: boolean) => void;
	/** Debug: HTTP status of the last lyrics fetch. */
	onFetch?: (status: string) => void;
	/** Debug: free-form log line. */
	onLog?: (text: string) => void;
	/** Debug: timing bookkeeping for the last playback sample. */
	onSample?: (sampleAgeMs: number | null, driftMs: number | null) => void;
};

/**
 * Playback clock and lyrics state, shared by the lyrics-server and yt-share
 * clients. Playback position is interpolated locally from the last server
 * sample, and the clock sleeps until something on screen can change.
 *
 * The owning app keeps its socket, queue, volume and activity handling and
 * reacts through the `on*` options.
 */
export class LyricsSync {
	// `song` and `lines` are only ever replaced, never edited in place, so they skip
	// Svelte's deep proxy (every line and word timing would otherwise be wrapped).
	song = $state.raw<SongData | null>(null);
	elapsed = $state(0);
	duration = $state(0);
	paused = $state(true);
	lines = $state.raw<Line[]>([]);
	active = $state(-1);
	/**
	 * performance.now() of the last song change. A pause right after one is
	 * usually the gap between two tracks, not a real pause, so the UI waits
	 * before hiding for it.
	 */
	lastSongChangeAt = $state(0);
	/**
	 * False from a song change until the position can be trusted: the first progress sample for
	 * the new song has arrived (or POSITION_SETTLE_MS passed, or playback is paused). The first
	 * position after a change can be a stale replay; drawing the lyrics at it would put them on
	 * the wrong line and then scroll across the whole song once the real position turns up.
	 */
	positionSettled = $state(false);
	state = $state<LyricsState>('idle');
	/** Last fetch/candidate details, for the debug panel and the song-info loader. */
	fetchInfo = $state<LyricsFetchInfo>({ ...EMPTY_FETCH_INFO });

	#options: LyricsSyncOptions;
	#clock: ReturnType<typeof setTimeout> | undefined;
	#baseElapsed = 0;
	#baseAt = 0;
	/** An outdated position that came with a pause and was ignored; repeats of it are ignored too. */
	#stalePause: number | null = null;
	#forcePosition = false;
	#fetchKey = '';
	#fetchId = 0;
	#fetchController: AbortController | null = null;
	#candidateController: AbortController | null = null;
	/** Invalidates an in-flight candidate switch when the song changes. */
	#candidateId = 0;
	/** The last lyrics payload, kept so the lines can be rebuilt when the duration turns up late. */
	#rawLyrics: unknown = null;
	#retryTimer: ReturnType<typeof setTimeout> | undefined;
	#retryCount = 0;
	#settleTimer: ReturnType<typeof setTimeout> | undefined;

	constructor(options: LyricsSyncOptions = {}) {
		this.#options = options;
	}

	get videoId(): string {
		return (this.song?.videoId ?? '').trim();
	}

	// ------------------------------------------------------------------
	// Server messages
	// ------------------------------------------------------------------

	/** `song_updated` / `playback_updated` payloads. */
	applySong(data: unknown): void {
		if (!data || typeof data !== 'object') return;
		const next = data as SongData;
		// A non-music media session (a video in a browser, a podcast page, ...)
		// must not drive the overlay. The server already filters these; an
		// older server may still push them, so keep the guard the old lyrics
		// page had.
		if (next.isMusicEligible === false) return;
		const videoId = typeof next.videoId === 'string' ? next.videoId.trim() : '';
		if (!videoId) {
			// Playback updates without a song only carry pause state.
			if (this.song && typeof next.isPaused === 'boolean') this.setPaused(next.isPaused);
			return;
		}

		// Late album arrival hashes to a new videoId for the same title+artist.
		// Refine metadata in place instead of wiping/re-entering the lyrics deck.
		const sameTrackRefinement =
			!!this.song &&
			this.song.videoId !== videoId &&
			!!this.song.title &&
			this.song.title === (next.title ?? '') &&
			this.song.artist === (next.artist ?? '') &&
			!(this.song.album ?? '').trim() &&
			!!(next.album ?? '').trim();
		const changed = this.song?.videoId !== videoId && !sameTrackRefinement;
		if (changed) {
			this.lastSongChangeAt = performance.now();
			this.#baseAt = 0; // no drift across songs
			this.#forcePosition = true;
			this.#stalePause = null;
			this.#options.onFetch?.('not requested');
			this.#log(`song ${videoId}`);
			this.lines = [];
			this.active = -1;
			this.state = 'loading';
			this.#fetchKey = '';
			this.#fetchId++; // invalidate any in-flight request for the previous song
			this.#abortRequests();
			this.#candidateId++;
			this.#dropLyricsSource();
			this.#setFetchInfo({ ...EMPTY_FETCH_INFO, revision: this.fetchInfo.revision + 1 });
			this.#awaitPosition();
		}
		const merged: SongData = {
			...(changed ? {} : this.song),
			...next,
			videoId,
			artist: (next.artist ?? '').trim() || (changed ? '' : (this.song?.artist ?? '')),
			album: (next.album ?? '').trim() || (changed ? '' : (this.song?.album ?? ''))
		};
		this.song = merged;
		this.#setDuration(Number(merged.songDuration) || 0);
		this.#options.onSong?.(merged, changed);
		this.#anchor(
			Number(merged.elapsedSeconds) || 0,
			Number(merged.sampledAtMs) || 0,
			!!merged.isPaused
		);
		this.setPaused(!!merged.isPaused);
		this.#syncActive(this.elapsed); // a seek while paused must still move the lyrics
		// paused, no progress samples follow: what we were given is all there is
		if (changed && merged.isPaused) this.#settlePosition();
		// Also retry fetching if an earlier message for this song arrived before
		// artist/title were populated (state remained 'idle'), or if album
		// metadata arrived before lyrics loaded.
		if (
			changed ||
			(!this.lines.length && (this.state === 'idle' || sameTrackRefinement))
		) {
			void this.fetchLyrics(merged);
		}
	}

	/** `song_progress` payloads. */
	applyProgress(data: unknown): void {
		if (!data || typeof data !== 'object') return;
		const progress = data as SongData;
		if (progress.videoId && this.song && progress.videoId !== this.song.videoId) return;
		if (Number(progress.songDuration) > 0) this.#setDuration(Number(progress.songDuration));
		const isPaused = typeof progress.isPaused === 'boolean' ? progress.isPaused : this.paused;
		this.#anchor(
			Number(progress.elapsedSeconds) || 0,
			Number(progress.sampledAtMs) || 0,
			isPaused
		);
		this.setPaused(isPaused);
		this.#syncActive(this.elapsed); // a seek while paused must still move the lyrics
		this.#settlePosition(); // a progress sample is a fresh reading: from here the position is real
	}

	/** Starts waiting for a trustworthy position (see `positionSettled`). */
	#awaitPosition(): void {
		clearTimeout(this.#settleTimer);
		this.positionSettled = false;
		this.#settleTimer = setTimeout(() => this.#settlePosition(), POSITION_SETTLE_MS);
	}

	#settlePosition(): void {
		clearTimeout(this.#settleTimer);
		this.#settleTimer = undefined;
		this.positionSettled = true;
	}

	/** `lyrics_updated` push from the server; ignored for another video. */
	handleLyricsPush(data: LyricsPush | undefined): void {
		if (!data?.videoId || data.videoId !== this.song?.videoId) return;
		this.#log('lyrics pushed by server');
		const hasCandidate =
			typeof data.candidateOffset === 'number' && typeof data.totalCandidates === 'number';
		this.#setFetchInfo({
			state: 'pushed',
			provider: data.provider ?? this.fetchInfo.provider,
			matchedCandidate: data.matchedCandidate ?? this.fetchInfo.matchedCandidate,
			candidateOffset: hasCandidate ? data.candidateOffset! : this.fetchInfo.candidateOffset,
			totalCandidates: hasCandidate ? data.totalCandidates! : this.fetchInfo.totalCandidates
		});
		this.setLyrics(data.lyrics);
	}

	/** Merges a change into the fetch info and bumps its revision. */
	#setFetchInfo(patch: Partial<LyricsFetchInfo>): void {
		this.fetchInfo = { ...this.fetchInfo, ...patch, revision: this.fetchInfo.revision + 1 };
	}

	/**
	 * Marks a candidate switch that was started outside the page (the wrapper's
	 * tray action): the song-info loader shows for it exactly like for a
	 * switch started here.
	 */
	markCandidatePending(pending: boolean): void {
		this.#setFetchInfo({ candidatePending: pending });
	}

	// ------------------------------------------------------------------
	// Lyrics
	// ------------------------------------------------------------------

	async fetchLyrics(song: SongData): Promise<void> {
		const videoId = song.videoId?.trim() ?? '';
		const artist = song.artist?.trim() ?? '';
		const title = song.title?.trim() ?? '';
		if (!videoId || !title) {
			this.state = this.lines.length ? 'ready' : 'idle';
			this.#options.onFetch?.('skipped: missing videoId or title');
			return;
		}
		const key = JSON.stringify([videoId, artist, title, song.album ?? '', song.songDuration ?? 0]);
		if (key === this.#fetchKey) return;
		this.#fetchKey = key;
		this.#fetchController?.abort();
		const controller = this.#fetchController = new AbortController();
		const request = ++this.#fetchId;
		this.state = 'loading';

		const base =
			this.#options.baseUrl?.() ??
			new URL(typeof window === 'undefined' ? 'http://localhost' : window.location.origin);
		const url = new URL('/api/v1/lyrics', base);
		const params = new URLSearchParams({
			videoId,
			artist,
			title,
			album: song.album ?? '',
			duration: String(song.songDuration ?? 0)
		});
		const excluded = this.#options.excludedLanguages?.() ?? [];
		if (excluded.length) params.set('translationExclude', excluded.join(','));
		url.search = params.toString();

		const started = performance.now();
		this.#options.onFetch?.('pending');
		this.#setFetchInfo({ state: 'pending', http: '', ms: null, provider: this.fetchInfo.provider });
		try {
			const response = await fetch(url, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]) });
			if (request !== this.#fetchId || controller.signal.aborted) return;
			const elapsed = Math.round(performance.now() - started);
			const status = `HTTP ${response.status}, ${elapsed} ms`;
			this.#options.onFetch?.(status);
			this.#log(`lyrics ${status}`);
			this.#setFetchInfo({ http: `HTTP ${response.status}`, ms: elapsed });
			if (!response.ok) {
				this.#setFetchInfo({ state: 'failed' });
				this.state = this.lines.length ? 'ready' : 'missing';
				// a missing song (404) will not appear by asking again; a struggling server might
				if (response.status >= 500 || response.status === 429) this.#retryLater(song, request);
				return;
			}
			const payload = (await response.json()) as {
				success?: boolean;
				data?: unknown;
				cached?: boolean;
				provider?: string;
			};
			if (request !== this.#fetchId || controller.signal.aborted) return;
			this.#setFetchInfo({
				state: 'done',
				cached: typeof payload?.cached === 'boolean' ? payload.cached : null,
				provider: payload?.provider ?? this.fetchInfo.provider
			});
			if (payload?.success && payload.data) this.setLyrics(payload.data);
			else this.state = this.lines.length ? 'ready' : 'missing';
		} catch (error) {
			if (request !== this.#fetchId || controller.signal.aborted) return;
			this.#options.onFetch?.(`failed: ${error}`);
			this.#log(`lyrics failed: ${error}`);
			this.#setFetchInfo({ state: 'failed' });
			this.#fetchKey = ''; // allow a later retry
			this.state = this.lines.length ? 'ready' : 'missing';
			this.#retryLater(song, request);
		}
	}

	/** Cycles to the next alternative lyrics version (the candidate list wraps around). */
	async nextCandidate(): Promise<void> {
		const song = this.song;
		const videoId = song?.videoId?.trim() ?? '';
		const artist = song?.artist?.trim() ?? '';
		const title = song?.title?.trim() ?? '';
		if (!song || !videoId || !title) return;
		const total = this.fetchInfo.totalCandidates;
		const offset =
			total != null && total > 0 ? ((this.fetchInfo.candidateOffset ?? -1) + 1) % total : 0;
		this.#candidateController?.abort();
		const controller = this.#candidateController = new AbortController();
		const request = ++this.#candidateId;
		const base =
			this.#options.baseUrl?.() ??
			new URL(typeof window === 'undefined' ? 'http://localhost' : window.location.origin);
		const url = new URL('/api/v1/lyrics/candidate', base);
		const params = new URLSearchParams({
			videoId,
			artist,
			title,
			album: song.album ?? '',
			duration: String(song.songDuration ?? 0),
			offset: String(offset)
		});
		const excluded = this.#options.excludedLanguages?.() ?? [];
		if (excluded.length) params.set('translationExclude', excluded.join(','));
		url.search = params.toString();

		const started = performance.now();
		this.#setFetchInfo({ state: 'pending', http: '', ms: null, candidatePending: true });
		this.#options.onFetch?.(`candidate ${offset + 1} pending`);
		try {
			const response = await fetch(url, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]) });
			if (request !== this.#candidateId || controller.signal.aborted) return;
			const elapsed = Math.round(performance.now() - started);
			this.#options.onFetch?.(`candidate HTTP ${response.status}, ${elapsed} ms`);
			this.#log(`candidate HTTP ${response.status}`);
			const payload = (await response.json().catch(() => null)) as {
				success?: boolean;
				data?: unknown;
				provider?: string;
				candidateOffset?: number;
				totalCandidates?: number;
				matchedCandidate?: string | null;
				error?: string;
			} | null;
			if (request !== this.#candidateId || controller.signal.aborted) return;
			const ok = response.ok && payload?.success === true;
			this.#setFetchInfo({
				state: ok ? 'done' : 'failed',
				candidatePending: false,
				http: `HTTP ${response.status}`,
				ms: elapsed,
				provider: payload?.provider ?? this.fetchInfo.provider,
				matchedCandidate: payload?.matchedCandidate ?? this.fetchInfo.matchedCandidate,
				candidateOffset: payload?.candidateOffset ?? this.fetchInfo.candidateOffset,
				totalCandidates: payload?.totalCandidates ?? this.fetchInfo.totalCandidates,
				cycle: this.fetchInfo.cycle + (ok ? 1 : 0)
			});
			if (ok && payload?.data) this.setLyrics(payload.data);
		} catch (error) {
			if (request !== this.#candidateId || controller.signal.aborted) return;
			this.#options.onFetch?.(`candidate failed: ${error}`);
			this.#log(`candidate failed: ${error}`);
			this.#setFetchInfo({ state: 'failed', candidatePending: false });
		}
	}

	/** Asks again after a network error or a server failure, a few times with growing pauses. */
	#retryLater(song: SongData, request: number): void {
		const delay = LYRICS_RETRY_DELAYS_MS[this.#retryCount];
		if (delay === undefined || this.lines.length) return;
		this.#retryCount++;
		this.#setFetchInfo({ retry: this.#retryCount });
		this.#log(`lyrics retry ${this.#retryCount}/${LYRICS_RETRY_DELAYS_MS.length} in ${delay / 1000} s`);
		clearTimeout(this.#retryTimer);
		this.#retryTimer = setTimeout(() => {
			// the song changed, or lyrics arrived another way (a server push) in the meantime
			if (request !== this.#fetchId || this.lines.length) return;
			this.#fetchKey = '';
			void this.fetchLyrics(song);
		}, delay);
	}

	/** Cancels transport as well as invalidating its results. */
	#abortRequests(): void {
		this.#fetchController?.abort(); this.#candidateController?.abort();
		this.#fetchController = this.#candidateController = null;
	}

	/** Forgets the current lyrics payload and any pending retry. */
	#dropLyricsSource(): void {
		this.#rawLyrics = null;
		this.#retryCount = 0;
		clearTimeout(this.#retryTimer);
		this.#retryTimer = undefined;
	}

	setLyrics(data: unknown): void {
		clearTimeout(this.#retryTimer);
		this.#retryCount = 0;
		this.#rawLyrics = data;
		this.#enrichFromLyrics(data);
		this.#applyLines(data);
	}

	/**
	 * When the media player omitted `album` (e.g. YouTube Music PWA) or
	 * `artist` (e.g. `ytm-rs`), fill them in from the matched lyrics metadata
	 * so `SongInfo` still displays them without triggering a new song change.
	 */
	#enrichFromLyrics(data: unknown): void {
		if (!this.song || !data || typeof data !== 'object') return;
		const raw = data as Record<string, unknown>;
		const str = (key: string) => (typeof raw[key] === 'string' ? (raw[key] as string).trim() : '');
		const fallbackAlbum = str('albumName') || str('album');
		const fallbackArtist = str('artistName') || str('artist');
		const needAlbum = !(this.song.album ?? '').trim() && !!fallbackAlbum;
		const needArtist = !(this.song.artist ?? '').trim() && !!fallbackArtist;
		if (!needAlbum && !needArtist) return;
		this.song = {
			...this.song,
			...(needAlbum ? { album: fallbackAlbum } : {}),
			...(needArtist ? { artist: fallbackArtist } : {})
		};
		this.#options.onSong?.(this.song, false);
	}

	#applyLines(data: unknown): void {
		this.lines = lyricsToLines(data, this.duration);
		this.state = this.lines.length ? 'ready' : 'missing';
		this.#syncActive(this.elapsed);
		if (!this.paused) this.#startClock(); // the next line's time may have changed
	}

	#setDuration(seconds: number): void {
		const known = this.duration > 0;
		this.duration = seconds;
		// lyrics that arrived before the duration did were built without the trailing-blank clamp
		if (!known && seconds > 0 && this.#rawLyrics) this.#applyLines(this.#rawLyrics);
	}

	// ------------------------------------------------------------------
	// Clock
	// ------------------------------------------------------------------

	/** Drops the current song and its lyrics (for example when the queue empties). */
	reset(): void {
		this.song = null;
		this.lines = [];
		this.active = -1;
		this.state = 'idle';
		this.#fetchKey = '';
		this.#fetchId++;
		this.#candidateId++;
		this.#abortRequests();
		this.#dropLyricsSource();
		this.#awaitPosition();
	}

	/** Explicit page teardown: cancel transport and timers, unlike a transient socket close. */
	cancelPending(): void {
		this.#fetchId++;
		this.#candidateId++;
		this.#abortRequests();
		this.#fetchKey = '';
		clearTimeout(this.#retryTimer);
		clearTimeout(this.#settleTimer);
		this.#retryTimer = this.#settleTimer = undefined;
		this.#setFetchInfo({ candidatePending: false });
	}

	/** Called when the socket closes: freeze the clock and show the paused state. */
	onSocketClosed(): void {
		this.#stopClock();
		this.paused = true;
	}

	/** Timers are slowed down in hidden tabs: catch up when the page is visible again. */
	wake(): void {
		if (typeof document !== 'undefined' && !document.hidden && !this.paused) this.#startClock();
	}

	#anchor(elapsed: number, sampledAtMs: number, paused: boolean): void {
		const age =
			!paused && sampledAtMs > 0
				? Math.max(0, Math.min(5, (Date.now() - sampledAtMs) / 1000))
				: 0;
		let next = Math.max(0, (Number.isFinite(elapsed) ? elapsed : 0) + age);
		// A pause often arrives with the player's last reported position, a little behind our clock.
		// Following it would scroll the lyrics back (the jiggle), so stay where we are.
		if (!paused) this.#stalePause = null;
		else if (!this.paused && this.#baseAt) {
			const ours = this.#estimate(performance.now());
			if (ours > next && ours - next < PAUSE_STALE_MAX_S) {
				this.#stalePause = next;
				next = ours;
			}
		} else if (this.#stalePause !== null && Math.abs(next - this.#stalePause) < 0.5) {
			next = this.#baseElapsed;
		}
		// positive drift: our clock was ahead of the server sample
		const drift = this.#baseAt ? Math.round((this.#estimate(performance.now()) - next) * 1000) : null;
		this.#options.onSample?.(sampledAtMs > 0 ? Math.round(Date.now() - sampledAtMs) : null, drift);
		if (drift !== null && Math.abs(drift) > 1000) {
			this.#forcePosition = true;
			this.#log(`jump ${drift} ms (seek or drift)`);
		}
		this.#baseElapsed = next;
		this.#baseAt = performance.now();
		this.elapsed = this.#baseElapsed;
	}

	#estimate(now: number): number {
		if (this.paused) return this.#baseElapsed;
		const value = this.#baseElapsed + (now - this.#baseAt) / 1000;
		return this.duration > 0 ? Math.min(value, this.duration) : value;
	}

	setPaused(paused: boolean): void {
		if (this.paused === paused) {
			if (!paused) this.#startClock();
			return;
		}
		// read before the flag flips, so pausing keeps the current position
		const position = this.#estimate(performance.now());
		this.paused = paused;
		if (paused) {
			this.#baseElapsed = this.elapsed = position;
			this.#stopClock();
			this.#syncActive(position);
		} else {
			this.#baseElapsed = this.elapsed;
			this.#baseAt = performance.now();
			this.#startClock();
		}
	}

	// No per-frame loop: sleep until something on screen can change (see nextTickDelay).
	#tick = (): void => {
		const value = this.#estimate(performance.now());
		this.elapsed = value;
		this.#syncActive(value);
		this.#clock = setTimeout(this.#tick, nextTickDelay(this.lines, this.active, value * 1000));
	};

	#startClock(): void {
		this.#stopClock();
		this.#tick();
	}

	#stopClock(): void {
		clearTimeout(this.#clock);
		this.#clock = undefined;
	}

	#syncActive(seconds: number): void {
		const index = resolveActive(this.lines, this.#forcePosition ? -1 : this.active, seconds * 1000);
		this.#forcePosition = false;
		if (index !== this.active) this.active = index;
	}

	#log(text: string): void {
		this.#options.onLog?.(text);
	}
}
