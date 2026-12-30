import type { Line } from './types';

/**
 * Every lyric timing constant, and the pure timing rules built on them.
 * All values are in milliseconds.
 */

/** How early the lyrics run: line change and scroll. */
export const SCROLL_LEAD_MS = 1000;
/** How early word sync runs: a quarter of the active-line scroll advance. */
export const WORD_SYNC_LEAD_MS = SCROLL_LEAD_MS / 4;
/**
 * After a song change the first position we are given can be a stale replay (a cached
 * `song_updated`, or no position at all) that the first `song_progress` corrects by many
 * lines. The lyrics are not drawn until that sample has arrived, or this long has passed.
 */
export const POSITION_SETTLE_MS = 1500;
/**
 * A server sample can land slightly behind our own clock. If the line we would step back
 * from starts within this window, stay on it instead of flipping back a line.
 */
export const STEP_BACK_GUARD_MS = 400;
/** A gap between two line-synced text lines longer than this gets an instrumental blank. */
export const GAP_FILL_THRESHOLD_MS = 12_000;
/** Silence after a word-synced line's final word longer than this gets an instrumental blank. */
export const WORD_GAP_FILL_THRESHOLD_MS = 6_000;
/** Where an injected blank sits, counted from the start of a line-synced line before it. */
export const BLANK_TARGET_GAP_MS = 5_000;
/** During a blank line, the three countdown dots run this long before the next line goes active. */
export const COUNTDOWN_MS = 3_000;
/** Any blank line of 3 s or more shows the countdown dots (shorter blanks are pruned on the frontend). */
export const COUNTDOWN_MIN_BLANK_MS = COUNTDOWN_MS;
/** Plain (unsynced) lyrics get this much time per line. */
export const PLAIN_LINE_MS = 4_000;
/** A line that becomes active again within this window does not bounce a second time. */
export const REPLAY_MS = 2500;
/** After browsing, the lyrics follow playback again this long after the last movement. */
export const BROWSE_REST_MS = 3000;
/** Pauses before asking the lyrics server again after a network error or a server failure. */
export const LYRICS_RETRY_DELAYS_MS: readonly number[] = [2_000, 5_000, 15_000];
/** The clock never sleeps for less than this. */
const MIN_TICK_MS = 10;

/** A playback position as the lyrics see it: lines change `SCROLL_LEAD_MS` early. */
export const ahead = (positionMs: number): number => positionMs + SCROLL_LEAD_MS;
/** Playback position for word sync: advances by a quarter of `SCROLL_LEAD_MS`. */
export const wordAhead = (positionMs: number): number => positionMs + WORD_SYNC_LEAD_MS;

/**
 * Countdown dots lit at `positionMs`, one more each second: 0 before the countdown, then 1 to 3.
 * `nextMs` is the time of the line after the blank.
 */
export function countdownDots(nextMs: number, positionMs: number): number {
	const left = nextMs - ahead(positionMs);
	if (left > COUNTDOWN_MS) return 0;
	return Math.min(3, Math.floor((COUNTDOWN_MS - left) / 1000) + 1);
}

/**
 * Which line is active at `positionMs`: the last line whose time has been reached once
 * the lead is added. `lines` must be sorted by time. `current` is the line active now,
 * used only for the step-back guard.
 */
export function resolveActive(lines: readonly Pick<Line, 't'>[], current: number, positionMs: number): number {
	const ms = ahead(positionMs);
	let low = 0;
	let high = lines.length - 1;
	let index = -1;
	while (low <= high) {
		const mid = (low + high) >> 1;
		if (lines[mid].t <= ms) {
			index = mid;
			low = mid + 1;
		} else {
			high = mid - 1;
		}
	}
	// a server sample can land slightly behind our own clock: don't flip back a line for that
	if (index === current - 1 && lines[current] && lines[current].t - ms < STEP_BACK_GUARD_MS) return current;
	return index;
}

/**
 * How long the clock may sleep from `positionMs`: until something on screen can change,
 * which is the next line scrolling in, the next word boundary or the next second.
 * Word-synced lines also need a tick at each line start and word boundary. The previous
 * line counts too: it is still being sung while the next one scrolls in early.
 */
export function nextTickDelay(lines: readonly Line[], active: number, positionMs: number): number {
	const nextLine = lines[active + 1]?.t ?? Infinity;
	let nextWord = Infinity;
	const consider = (t: number) => {
		if (t > positionMs && t < nextWord) nextWord = t;
	};
	for (const line of [lines[active - 1], lines[active]]) {
		if (!line) continue;
		consider(line.t - WORD_SYNC_LEAD_MS);
		if (line.words) for (const word of line.words) consider(word.t - WORD_SYNC_LEAD_MS);
	}
	// a blank line also needs a tick as each countdown dot starts
	const after = lines[active + 1];
	if (lines[active]?.blank && after) {
		for (let left = COUNTDOWN_MS; left > 0; left -= 1000) consider(after.t - SCROLL_LEAD_MS - left);
	}
	const wait = Math.min(nextLine - ahead(positionMs), nextWord - positionMs, 1000 - (positionMs % 1000));
	return Math.max(MIN_TICK_MS, wait) + 1;
}
