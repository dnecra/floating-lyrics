/**
 * Every limit and default for lyric font size and lyric container width,
 * plus the rule that ties the two together.
 *
 * Font sizes are in px, on the nominal 32px desktop scale. The page renders
 * them as a zoom factor (px / 32) on top of the responsive base size in
 * app.css, so a "32" is the base size on every screen.
 */

// ── font size (px) ──────────────────────────────────────────────────────────
export const FONT_SIZE_DEFAULT = 32;
export const FONT_SIZE_MIN = 20;
export const FONT_SIZE_MAX = 128;
/** One mouse-wheel notch. */
export const FONT_SIZE_STEP = 4;
/** The size app.css treats as zoom 1. */
export const FONT_SIZE_BASE = 32;

// ── lyric container width (% of the stage) ─────────────────────────────────
export const WIDTH_DEFAULT = 15;
export const WIDTH_MIN = 10;
export const WIDTH_MAX = 100;

// ── smart override ──────────────────────────────────────────────────────────
// The container width decides how large the text may be:
//   • the narrower the container, the lower the biggest allowed font size
//   • the wider the container, the higher the smallest allowed font size
// Both bounds are straight lines between these anchor values, so they move
// continuously with the width. A continuous bound, clamped against a font size,
// gives a continuous font size: nothing steps or jumps while the width is dragged.
//
//   width      10%          →          100%
//   max font   36                      128  (FONT_SIZE_MAX)
//   min font   20 (FONT_SIZE_MIN)      28
//
// Keep MAX_AT_MIN_WIDTH above the default size at the default width, and
// MIN_AT_MAX_WIDTH below it, so the defaults always sit inside their own bounds.
//
// The wheel can detach the font size from these bounds (it then only respects
// FONT_SIZE_MIN/MAX) until the container width is changed again.
export const MAX_FONT_AT_MIN_WIDTH = 36;
export const MIN_FONT_AT_MAX_WIDTH = 28;

export type FontBounds = { min: number; max: number };

const clamp = (value: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, value));

export const clampWidth = (width: number) => clamp(width, WIDTH_MIN, WIDTH_MAX);

/** The font sizes (px) allowed at a given container width. Continuous in `width`, and min <= max everywhere. */
export function fontBoundsForWidth(width: number): FontBounds {
	const t = (clampWidth(width) - WIDTH_MIN) / (WIDTH_MAX - WIDTH_MIN);
	return {
		min: FONT_SIZE_MIN + (MIN_FONT_AT_MAX_WIDTH - FONT_SIZE_MIN) * t,
		max: MAX_FONT_AT_MIN_WIDTH + (FONT_SIZE_MAX - MAX_FONT_AT_MIN_WIDTH) * t
	};
}

export const clampFontSize = (size: number, bounds: FontBounds) => clamp(size, bounds.min, bounds.max);

/**
 * One wheel notch from `current`, in `direction` (+1 bigger, -1 smaller), staying inside `bounds`.
 * The bounds move with the width and are rarely on the step grid, so a size sitting on a bound
 * first moves to the next grid line and from there steps 4px at a time.
 */
export function stepFontSize(current: number, direction: number, bounds: FontBounds): number {
	const EPS = 1e-6;
	const q = current / FONT_SIZE_STEP;
	const next = (direction > 0 ? Math.floor(q + EPS) + 1 : Math.ceil(q - EPS) - 1) * FONT_SIZE_STEP;
	return clampFontSize(next, bounds);
}
