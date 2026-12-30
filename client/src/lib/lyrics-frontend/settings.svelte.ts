import {
	clampFontSize,
	clampWidth,
	FONT_SIZE_BASE,
	FONT_SIZE_DEFAULT,
	FONT_SIZE_MAX,
	FONT_SIZE_MIN,
	fontBoundsForWidth,
	stepFontSize,
	WIDTH_DEFAULT,
	type FontBounds
} from './lyric-limits';
import { readStoredJson, writeStoredJson } from './storage';
import type { LyricMode, LyricAnimation, BackgroundPreset, ColorTheme, FontWeightPreset, Place, VerticalPlace, RomanizationMode, LyricFont } from './types';

/**
 * Scroller settings, persisted under their own key. The full player and the
 * legacy client share `lyricsSettings` on this origin; using a separate key
 * keeps the scroller from clobbering their schema.
 */
const STORAGE_KEY = 'lyricScrollerSettings';
/**
 * Bumped when the defaults of font size, font weight and width changed.
 * Settings saved by an older version would otherwise override the new defaults forever
 * (an old width of 90% is not even allowed any more), so those three are not carried over.
 * Everything else the user picked (theme, position, subtitles...) is kept.
 */
const SCHEMA_VERSION = 2;

export const FONT_WEIGHTS: Record<FontWeightPreset, { main: number; translation: number }> = {
	thin: { main: 400, translation: 400 },
	regular: { main: 600, translation: 500 },
	bold: { main: 800, translation: 600 }
};

export const ROMANIZATION_MODES: RomanizationMode[] = ['both', 'romanized', 'translated', 'off'];
export const LYRIC_FONTS: LyricFont[] = [
	'inter-tight',
	'nunito',
	'plus-jakarta-sans',
	'momo-trust-display',
	'geist-mono'
];
export const FONT_FAMILY_NAMES: Record<LyricFont, string> = {
	'inter-tight': 'Inter Tight',
	nunito: 'Nunito',
	'plus-jakarta-sans': 'Plus Jakarta Sans',
	'momo-trust-display': 'Momo Trust Display',
	'geist-mono': 'Geist Mono'
};
export const FONT_FAMILY_CSS: Record<LyricFont, string> = {
	'inter-tight': "'Inter Tight Variable', sans-serif",
	nunito: "'Nunito', sans-serif",
	'plus-jakarta-sans': "'Plus Jakarta Sans', sans-serif",
	'momo-trust-display': "'Momo Trust Display', sans-serif",
	'geist-mono': "'Geist Mono', monospace"
};
/** Tighter display tracking for non-tight fonts so they match Inter Tight's compact feel. */
export const FONT_FAMILY_TRACKING: Record<LyricFont, string> = {
	'inter-tight': 'normal',
	nunito: '-0.025em',
	'plus-jakarta-sans': '-0.03em',
	'momo-trust-display': '-0.025em',
	'geist-mono': '-0.03em'
};
export const FONT_WEIGHT_PRESETS: FontWeightPreset[] = ['thin', 'regular', 'bold'];
export const BACKGROUND_PRESETS: BackgroundPreset[] = ['none', 'half', 'solid'];
export const COLOR_THEMES: ColorTheme[] = ['white', 'rose', 'amber', 'mint', 'sky', 'violet', 'dynamic'];
export const LYRIC_ANIMATIONS: LyricAnimation[] = ['bounce', 'wave', 'slide', 'none'];
export const LYRIC_MODES: LyricMode[] = ['scroll', 'focus', 'single'];

type SavedSettings = {
	version?: number;
	romanizationMode?: RomanizationMode;
	fontWeightPreset?: FontWeightPreset;
	fontFamily?: LyricFont;
	backgroundPreset?: BackgroundPreset;
	position?: Place;
	verticalPosition?: VerticalPlace;
	colorTheme?: ColorTheme;
	width?: number;
	/** The size the user chose, in px. What is drawn may be different (see `effectiveFontSize`). */
	fontSize?: number;
	karaoke?: boolean;
	showAlbum?: boolean;
	disableIntro?: boolean;
	lyricAnimation?: LyricAnimation;
	lyricMode?: LyricMode;
};

export function nextInCycle<T>(list: T[], value: T): T {
	return list[(Math.max(0, list.indexOf(value)) + 1) % list.length];
}

/** Font size limits when the wheel has detached the size from the container width. */
const FREE_BOUNDS: FontBounds = { min: FONT_SIZE_MIN, max: FONT_SIZE_MAX };

class ScrollerSettings {
	romanizationMode = $state<RomanizationMode>('both');
	fontWeightPreset = $state<FontWeightPreset>('bold');
	fontFamily = $state<LyricFont>('inter-tight');
	backgroundPreset = $state<BackgroundPreset>('solid');
	colorTheme = $state<ColorTheme>('dynamic');
	position = $state<Place>('left');
	verticalPosition = $state<VerticalPlace>('bottom');
	/** Lyric container width, % of the stage. */
	#width = $state(WIDTH_DEFAULT);
	get width(): number {
		return this.#width;
	}
	/** Any width change (handle drag, keyboard nudge, load) ties the font size to the width again. */
	set width(value: number) {
		this.#width = value;
		this.widthTied = true;
	}
	/**
	 * True while the font size follows the width-derived bounds. The wheel
	 * detaches it (global limits only) until the width is changed again.
	 */
	widthTied = $state(true);
	/**
	 * The font size the user asked for (px). It is never rewritten by the width, so
	 * dragging the container narrow and back again gives the same size back.
	 */
	fontSize = $state(FONT_SIZE_DEFAULT);
	karaoke = $state(true);
	showAlbum = $state(true);
	disableIntro = $state(false);
	lyricAnimation = $state<LyricAnimation>('bounce');
	lyricMode = $state<LyricMode>('scroll');

	/** What the current width allows, px. Moves continuously with `width`. */
	fontBounds = $derived(fontBoundsForWidth(this.width));
	/**
	 * What is actually drawn: the chosen size, pulled inside the current bounds.
	 * After a wheel step the width bounds no longer apply, only the global ones.
	 */
	effectiveFontSize = $derived(
		clampFontSize(this.fontSize, this.widthTied ? this.fontBounds : FREE_BOUNDS)
	);
	/** The same size as a factor of the base size in app.css: what `--z` and the mover work in. */
	zoom = $derived(this.effectiveFontSize / FONT_SIZE_BASE);

	private saveTimer: ReturnType<typeof setTimeout> | null = null;

	/**
	 * One wheel notch. Starts from what is on screen. The wheel also detaches
	 * the size from the width-derived bounds: from here it steps within the
	 * global limits until a width change ties it back.
	 */
	stepFont(direction: number): void {
		const steps = Math.abs(Math.round(direction));
		if (!steps) return;
		const sign = Math.sign(direction);
		let size = this.effectiveFontSize;
		this.widthTied = false;
		for (let i = 0; i < steps; i++) size = stepFontSize(size, sign, FREE_BOUNDS);
		this.fontSize = size;
	}

	load(): void {
		const injectedDisableIntro =
			typeof window !== 'undefined'
				? (window as Window & { __FLOATING_LYRICS_DISABLE_INTRO__?: unknown })
						.__FLOATING_LYRICS_DISABLE_INTRO__
				: undefined;
		if (typeof injectedDisableIntro === 'boolean') {
			this.disableIntro = injectedDisableIntro;
		}
		const saved = readStoredJson(STORAGE_KEY) as SavedSettings | null;
		if (!saved || typeof saved !== 'object') return;
		const current = saved.version === SCHEMA_VERSION;
		if (ROMANIZATION_MODES.includes(saved.romanizationMode as RomanizationMode)) {
			this.romanizationMode = saved.romanizationMode as RomanizationMode;
		}
		if (saved.fontFamily && LYRIC_FONTS.includes(saved.fontFamily)) this.fontFamily = saved.fontFamily;
		if (current && FONT_WEIGHT_PRESETS.includes(saved.fontWeightPreset as FontWeightPreset)) {
			this.fontWeightPreset = saved.fontWeightPreset as FontWeightPreset;
		}
		if (BACKGROUND_PRESETS.includes(saved.backgroundPreset as BackgroundPreset)) {
			this.backgroundPreset = saved.backgroundPreset as BackgroundPreset;
		}
		if (COLOR_THEMES.includes(saved.colorTheme as ColorTheme)) {
			this.colorTheme = saved.colorTheme as ColorTheme;
		}
		if (saved.position === 'left' || saved.position === 'middle' || saved.position === 'right') {
			this.position = saved.position;
		}
		if (
			saved.verticalPosition === 'bottom' ||
			saved.verticalPosition === 'center' ||
			saved.verticalPosition === 'top'
		) {
			this.verticalPosition = saved.verticalPosition;
		}
		if (typeof saved.karaoke === 'boolean') this.karaoke = saved.karaoke;
		if (typeof saved.showAlbum === 'boolean') this.showAlbum = saved.showAlbum;
		if (typeof injectedDisableIntro !== 'boolean' && typeof saved.disableIntro === 'boolean') {
			this.disableIntro = saved.disableIntro;
		}
		if (LYRIC_MODES.includes(saved.lyricMode as LyricMode)) this.lyricMode = saved.lyricMode as LyricMode;
		if (LYRIC_ANIMATIONS.includes(saved.lyricAnimation as LyricAnimation)) {
			this.lyricAnimation = saved.lyricAnimation as LyricAnimation;
		}
		if (current && Number.isFinite(saved.width)) this.width = clampWidth(Number(saved.width));
		// only the global range here: the size the user chose is kept even if today's width does not allow it
		if (current && Number.isFinite(saved.fontSize)) {
			this.fontSize = Math.min(FONT_SIZE_MAX, Math.max(FONT_SIZE_MIN, Number(saved.fontSize)));
		}
	}

	save(): void {
		const snapshot: SavedSettings = {
			version: SCHEMA_VERSION,
			romanizationMode: this.romanizationMode,
			fontWeightPreset: this.fontWeightPreset,
			fontFamily: this.fontFamily,
			backgroundPreset: this.backgroundPreset,
			position: this.position,
			verticalPosition: this.verticalPosition,
			colorTheme: this.colorTheme,
			width: this.width,
			fontSize: this.fontSize,
			karaoke: this.karaoke,
			showAlbum: this.showAlbum,
			disableIntro: this.disableIntro,
			lyricAnimation: this.lyricAnimation,
			lyricMode: this.lyricMode
		};
		writeStoredJson(STORAGE_KEY, snapshot);
	}

	/** Debounced save for values that change rapidly (wheel zoom). */
	scheduleSave(delay = 350): void {
		if (this.saveTimer) clearTimeout(this.saveTimer);
		this.saveTimer = setTimeout(() => {
			this.saveTimer = null;
			this.save();
		}, delay);
	}
}

export const settings = new ScrollerSettings();
if (typeof window !== 'undefined') settings.load();
