// Splits a lyric line into boxes exactly like the legacy client: on whitespace
// only. `space`: a space follows this box.
export type Word = { text: string; space: boolean };

export function words(line: string): Word[] {
	const chunks = line.trim().split(/\s+/);
	return chunks.map((text, index) => ({ text, space: index < chunks.length - 1 }));
}

// Text that is empty, only music notes, or dot/ellipsis interlude markers
// (e.g. `• • •`, `···`, `⋯`, `...`). This is the one definition of an
// instrumental ("blank") line: lrc.ts uses it to set `Line.blank` and to place
// injected blanks, and Lyrics.svelte uses it for individual note words.
const NOTE = /^[\s♪♫♬♩🎵🎶\uFE0F]*$/u;
const DOT_INTERLUDE = /^\s*(?:[•·⋯…](?:\s*[•·⋯…])*|\.(?:\s*\.){1,})\s*$/u;
export const isNote = (text: string): boolean => NOTE.test(text) || DOT_INTERLUDE.test(text);
