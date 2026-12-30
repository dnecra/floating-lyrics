/** One word (or whitespace run) carrying its own timestamp, in ms. */
export type TimedWord = { t: number; text: string };

/** Song and playback state as pushed by either server over `/ws`. */
export type SongData = {
	videoId?: string;
	title?: string;
	artist?: string;
	album?: string;
	imageSrc?: string;
	elapsedSeconds?: number;
	songDuration?: number;
	isPaused?: boolean;
	sampledAtMs?: number;
	/** Only the lyrics server's song-state machine answers this. */
	isMusicEligible?: boolean | null;
};


export type Line = {
	t: number;
	text?: string;
	roma?: string;
	tr?: string;
	/** Per-word timings parsed from word-synced LRC. */
	words?: TimedWord[];
	/** Blank/instrumental line (rendered as ♪). */
	blank?: boolean;
	/** Set on blanks injected by gap-fill. */
	injected?: 'leading' | 'mid' | 'trailing';
};

export type LyricMode = 'scroll' | 'focus' | 'single';
export type LyricAnimation = 'bounce' | 'wave' | 'slide' | 'none';
export type Place = 'left' | 'middle' | 'right';
export type VerticalPlace = 'bottom' | 'center' | 'top';
export type RomanizationMode = 'both' | 'romanized' | 'translated' | 'off';
export type FontWeightPreset = 'thin' | 'regular' | 'bold';
export type BackgroundPreset = 'none' | 'half' | 'solid';
export type ColorTheme = 'white' | 'rose' | 'amber' | 'mint' | 'sky' | 'violet' | 'dynamic';

export type LyricFont = 'inter-tight' | 'nunito' | 'plus-jakarta-sans' | 'momo-trust-display' | 'geist-mono';
