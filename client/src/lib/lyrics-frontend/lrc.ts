import {
	BLANK_TARGET_GAP_MS,
	COUNTDOWN_MS,
	GAP_FILL_THRESHOLD_MS,
	PLAIN_LINE_MS,
	WORD_GAP_FILL_THRESHOLD_MS
} from './timing';
import type { Line, TimedWord } from './types';
import { isNote } from './words';

/** One parsed LRC line. `sourceIndex` is its index in the raw split, like the server. */
type TimedLine = { t: number; text: string; sourceIndex: number; words?: TimedWord[] };

// Same shape the server's cache-player parser accepts: optional fraction,
// `.` or `:` before it. `[00:10.20] text`.
const LRC_LINE = /^\[(\d+):(\d+)(?:[.:](\d+))?\](.*)$/;
// Enhanced LRC word timestamp: `<00:10.20>`.
const WORD_TAG = /<(\d+):(\d+)(?:[.:](\d+))?>/g;

function tagMs(minutes: string, seconds: string, fraction: string | undefined): number {
	const ms = fraction ? Number(fraction.padEnd(3, '0').slice(0, 3)) : 0;
	return (Number(minutes) * 60 + Number(seconds)) * 1000 + ms;
}

/**
 * Splits enhanced LRC line text into its plain text and one timed chunk per
 * word. Tags mark the start of the chunk that follows them.
 */
function splitWordTags(source: string, lineMs: number): { text: string; words: TimedWord[] } {
	if (!source.includes('<')) return { text: source, words: [] };
	const words: TimedWord[] = [];
	let text = '';
	let cursor = 0;
	let time = lineMs;
	// Tags leave the whitespace around them in adjacent chunks; keep only one
	// separator at each boundary so the stripped text reads normally.
	const push = (chunk: string, at: number) => {
		if (!chunk) return;
		let value = chunk;
		if (!text || /\s$/.test(text)) value = value.replace(/^\s+/, '');
		if (!value) return;
		text += value;
		words.push({ t: at, text: value });
	};
	WORD_TAG.lastIndex = 0;
	let match: RegExpExecArray | null;
	while ((match = WORD_TAG.exec(source))) {
		push(source.slice(cursor, match.index), time);
		time = tagMs(match[1], match[2], match[3]);
		cursor = match.index + match[0].length;
	}
	push(source.slice(cursor), time);
	return { text, words };
}

export function parseLrc(source: string): TimedLine[] {
	const lines: TimedLine[] = [];
	source.split(/\r?\n/).forEach((raw, sourceIndex) => {
		const match = LRC_LINE.exec(raw);
		if (!match) return;
		const minutes = Number(match[1]);
		const seconds = Number(match[2]);
		// The fraction is padded/truncated to three digits, so `[00:10.5]` is 10.5 s.
		const fraction = match[3] ? Number(match[3].padEnd(3, '0').slice(0, 3)) / 1000 : 0;
		const t = Math.round((minutes * 60 + seconds + fraction) * 1000);
		const { text, words } = splitWordTags(match[4], t);
		lines.push({
			t,
			text: text.trim(),
			sourceIndex,
			...(words.length ? { words } : {})
		});
	});
	return lines;
}

type AssistEntry = { time?: unknown; t?: unknown; text?: unknown; sourceIndex?: unknown };

/**
 * Romanized/translated lyrics arrive either as an LRC string (older cache
 * entries) or as `{ time, text, sourceIndex }[]` with `time` in seconds.
 */
function parseAssist(value: unknown): TimedLine[] | null {
	if (typeof value === 'string') return parseLrc(value);
	if (!Array.isArray(value)) return null;
	const out: TimedLine[] = [];
	for (const entry of value as AssistEntry[]) {
		if (!entry || typeof entry.text !== 'string') continue;
		const time = Number(entry.time ?? entry.t);
		if (!Number.isFinite(time)) continue;
		out.push({
			t: Math.round(time * 1000),
			text: entry.text.trim(),
			sourceIndex: Number.isInteger(entry.sourceIndex) ? Number(entry.sourceIndex) : -1
		});
	}
	return out;
}

type AssistMap = { bySource: Map<number, string>; byTime: Map<number, string> };

function buildAssistMap(entries: TimedLine[] | null): AssistMap {
	const bySource = new Map<number, string>();
	const byTime = new Map<number, string>();
	for (const entry of entries ?? []) {
		if (!entry.text) continue;
		if (entry.sourceIndex >= 0) bySource.set(entry.sourceIndex, entry.text);
		byTime.set(entry.t, entry.text);
	}
	return { bySource, byTime };
}

function resolveAssist(map: AssistMap, line: TimedLine): string {
	return map.bySource.get(line.sourceIndex) ?? map.byTime.get(line.t) ?? '';
}

function firstString(...values: unknown[]): string {
	for (const value of values) {
		if (typeof value === 'string' && value.trim()) return value;
	}
	return '';
}

/**
 * Collapses a run of blank lines into one. The first one stays, so it lasts from
 * its own start until the next text line. A run that opens the song also takes
 * over the silence before it.
 */
export function mergeBlankLines(lines: Line[]): Line[] {
	const out = lines.filter((line, i) => !(line.blank && lines[i - 1]?.blank));
	if (out[0]?.blank && out[0].t > 0) out[0] = { ...out[0], t: 0 };
	return out;
}

/**
 * Removes blank lines shorter than `minDurationMs` (default 3 s) on the
 * frontend only (raw cached lyrics remain untouched), so every remaining
 * non-trailing blank line is long enough to immediately show the 3 s
 * countdown dots.
 */
export function pruneShortBlankLines(lines: Line[], minDurationMs = COUNTDOWN_MS): Line[] {
	return lines.filter((line, i) => {
		if (!line.blank) return true;
		const next = lines[i + 1];
		if (!next) return true; // keep trailing outro blank
		return next.t - line.t >= minDurationMs;
	});
}

/**
 * Injects instrumental blank lines on the frontend only: a leading blank ONLY
 * when the first line is not already blank and starts after 3 seconds, a
 * mid-gap blank inside long gaps between two text lines, and a trailing blank
 * after the last text line (clamped just before the song ends when the
 * duration is known).
 */
export function injectBlankLines(lines: Line[], durationSeconds = 0): Line[] {
	if (!lines.length) return lines;
	const isBlank = (line: Line | undefined) => !line || isNote(line.text ?? '');
	const out: Line[] = [];

	const first = lines[0];
	if (!isBlank(first) && first.t >= COUNTDOWN_MS) {
		out.push({ t: 0, text: '', blank: true, injected: 'leading' });
	}

	for (let i = 0; i < lines.length; i += 1) {
		const line = lines[i];
		out.push(line);
		const next = lines[i + 1];
		if (!next || isBlank(line) || isBlank(next)) continue;
		let blankTime: number | null = null;
		if (line.words?.length) {
			// Word-synced line: we know when the final word starts; estimate its end
			// so long instrumental pauses get a ♪ + 3-dot countdown without cutting lyrics short.
			const lastWord = line.words[line.words.length - 1];
			const estEnd = lastWord.t + Math.min(1200, Math.max(300, lastWord.text.trim().length * 80));
			if (next.t - estEnd >= WORD_GAP_FILL_THRESHOLD_MS) {
				blankTime = estEnd + 1500;
			}
		} else if (next.t - line.t >= GAP_FILL_THRESHOLD_MS) {
			blankTime = line.t + BLANK_TARGET_GAP_MS;
		}
		if (blankTime !== null && next.t - blankTime >= COUNTDOWN_MS) {
			out.push({ t: blankTime, text: '', blank: true, injected: 'mid' });
		}
	}

	const last = lines[lines.length - 1];
	if (!isBlank(last)) {
		const limit = durationSeconds > 0 ? durationSeconds * 1000 : 0;
		let trailing = last.t + BLANK_TARGET_GAP_MS;
		if (limit > 0 && trailing > limit) trailing = Math.max(0, limit - 50);
		out.push({ t: trailing, text: '', blank: true, injected: 'trailing' });
	}

	return out;
}

/**
 * Normalizes the lyrics data returned by `/api/v1/lyrics` (or broadcast in a
 * `lyrics_updated` message) into the line model the player renders.
 */
export function lyricsToLines(data: unknown, durationSeconds = 0): Line[] {
	if (!data || typeof data !== 'object') return [];
	const raw = data as Record<string, unknown>;

	const wordSynced = firstString(raw.wordSyncedLyrics, raw.wordSyncLyrics, raw.wordSynced);
	const synced = firstString(raw.syncedLyrics, raw.syncLyrics, raw.synced);
	// Word-synced lyrics carry everything the line-synced form does, plus
	// per-word timings, so prefer them when the server sends both.
	let main = wordSynced ? parseLrc(wordSynced) : [];
	if (!main.length && synced) main = parseLrc(synced);
	const roma = parseAssist(raw.romanizedSyncedLyrics ?? raw.romanizedLyrics);
	let translation = parseAssist(raw.translatedSyncedLyrics ?? raw.translatedLines);

	// Translation-only payloads become the main lines instead of a sub-row.
	if (!main.length && translation?.length) {
		main = translation;
		translation = null;
	}
	if (!main.length) {
		const plain = firstString(raw.plainLyrics, raw.plain, raw.lyrics);
		if (plain) {
			main = plain
				.split(/\r?\n/)
				.map((text, sourceIndex) => ({ t: sourceIndex * PLAIN_LINE_MS, text: text.trim(), sourceIndex }))
				.filter((line) => line.text);
		}
	}
	if (!main.length) return [];

	const romaMap = buildAssistMap(roma);
	const translationMap = buildAssistMap(translation);
	const mapped = main
		.slice()
		.sort((a, b) => a.t - b.t)
		.map((line) => {
			const romaText = resolveAssist(romaMap, line);
			const translationText = resolveAssist(translationMap, line);
			const out: Line = { t: line.t, text: line.text, blank: isNote(line.text) };
			if (line.words?.length) out.words = line.words;
			if (romaText && romaText !== line.text) out.roma = romaText;
			if (translationText && translationText !== line.text && translationText !== romaText) {
				out.tr = translationText;
			}
			return out;
		});
	return injectBlankLines(pruneShortBlankLines(mergeBlankLines(mapped)), durationSeconds);
}
