<script lang="ts">
	import { animate, stagger } from 'motion';
	import { onMount } from 'svelte';
	import { clampWidth as limitWidth, WIDTH_DEFAULT, WIDTH_MAX, WIDTH_MIN } from './lyric-limits';
	import { BACKGROUND_PRESETS, COLOR_THEMES, FONT_WEIGHT_PRESETS, nextInCycle, ROMANIZATION_MODES, LYRIC_FONTS, FONT_FAMILY_NAMES } from './settings.svelte';
	import type { LyricMode, LyricAnimation, BackgroundPreset, ColorTheme, FontWeightPreset, Place, RomanizationMode, LyricFont } from './types';

	type Props = {
		romanizationMode?: RomanizationMode;
		fontWeightPreset?: FontWeightPreset;
		fontFamily?: LyricFont;
		backgroundPreset?: BackgroundPreset;
		place?: Place;
		colorTheme?: ColorTheme;
		width?: number;
		/** Whether the button bar is showing. The page uses it to move the song info out of the way. */
		visible?: boolean;
		/** Keeps the bar open regardless of hover (the Alt+Shift+F hold). */
		forceVisible?: boolean;
		/** Shows the top-right close button while Lyric Control is latched from the tray. */
		showClose?: boolean;
		closeLyricControl?: () => void;
		hasSubs?: boolean;
		hasWords?: boolean;
		karaoke?: boolean;
		lyricAnimation?: LyricAnimation;
		lyricMode?: LyricMode;
		/** Changes the font size by this many steps; positive is bigger. */
		onFontStep?: (steps: number) => void;
	};

	let {
		romanizationMode = $bindable<RomanizationMode>('both'),
		fontWeightPreset = $bindable<FontWeightPreset>('bold'),
		fontFamily = $bindable<LyricFont>('inter-tight'),
		backgroundPreset = $bindable<BackgroundPreset>('solid'),
		colorTheme = $bindable<ColorTheme>('dynamic'),
		place = $bindable<Place>('middle'),
		width = $bindable(WIDTH_DEFAULT),
		visible = $bindable(false),
		forceVisible = false,
		showClose = false,
		closeLyricControl = () => {},
		hasSubs = false,
		hasWords = false,
		karaoke = $bindable(true),
		lyricAnimation = $bindable<LyricAnimation>('bounce'),
		lyricMode = $bindable<LyricMode>('scroll'),
		onFontStep = () => {}
	}: Props = $props();

	// Width is a percentage of the stage. The font size limits follow it (see lyric-limits.ts)
	// unless the wheel has detached the size; changing the width ties it back.
	const MIN = WIDTH_MIN;
	const MAX = WIDTH_MAX;
	const IDLE_TOUCH = 4000; // touch has no hover: the controls go away after this long without a touch
	const PLACES: Place[] = ['left', 'middle', 'right'];
	const calm = () => matchMedia('(prefers-reduced-motion: reduce)').matches;

	const aligns = $derived(place === 'left' ? [1, 1, 1] : place === 'middle' ? [3, 1, 3] : [5, 1, 5]);

	function cyclePlace() {
		place = PLACES[(PLACES.indexOf(place) + 1) % PLACES.length];
	}
	function clampWidth(value: number) {
		return Math.round(limitWidth(value));
	}

	let bar: HTMLElement;
	let dragging = $state(false);
	let open = $state(false); // the controls are up (the width guide follows this)
	// while a width handle is dragged, the bar hands its spot back to the song info
	$effect.pre(() => {
		visible = (open || forceVisible) && !dragging;
	});
	let inside = false; // a mouse or pen is somewhere over the page
	let hasFocus = false; // keyboard focus is on a control
	let hideTimer: ReturnType<typeof setTimeout> | undefined;
	let wasShown = false;
	let reveal = 0; // which button reveal is the latest
	let drag: { id: number; side: string; left: number; size: number; x: number } | null = null;
	let frame = 0;
	const DRAG_STEP = 18; // px of vertical drag per font step
	let sizing = $state<{ id: number; y: number } | null>(null); // the size grip is held

	function show() {
		clearTimeout(hideTimer);
		open = true;
	}
	function hideSoon(delay = 350) {
		clearTimeout(hideTimer);
		if (inside || hasFocus || drag || sizing) return;
		hideTimer = setTimeout(() => (open = false), delay);
	}

	// The controls open from the lyric region (where the lyrics rest). Once open, the way
	// down to the buttons counts too, so the pointer can travel there without losing them.
	const REACH = 24; // px of slack around the region
	function overRegion(e: PointerEvent): boolean {
		if (e.target instanceof Element && e.target.closest('.ctl-item, .lyric-control-close, .edge, .font-rail')) return true;
		const region = document.querySelector<HTMLElement>('.deck:not([inert]) .lyric-region');
		const box = region?.getBoundingClientRect();
		let area: { left: number; right: number; top: number; bottom: number };
		if (box && region?.childElementCount) {
			// The region holds every line of the song, so its own box spans the whole column.
			// The mover publishes where the lines actually rest, in stage coordinates:
			// hover there, not over the empty container around it.
			const stage = region.closest<HTMLElement>('.lyric-container')?.getBoundingClientRect();
			const top = Number(region.dataset.top);
			const bottom = Number(region.dataset.bottom);
			area =
				stage && region.dataset.top != null && region.dataset.bottom != null
					? { left: box.left, right: box.right, top: stage.top + top, bottom: stage.top + bottom }
					: { left: box.left, right: box.right, top: box.top, bottom: box.bottom };
		} else {
			// no lyrics to hover: the width guide's area stands in, so the controls stay reachable
			const guide = document.querySelector('.width-guide');
			if (!guide) return false;
			area = guide.getBoundingClientRect();
		}
		let { left, right, top, bottom } = area;
		if (open) {
			// the size control sits above the lyrics: the way up to it counts too
			const rail = document.querySelector('.font-rail')?.getBoundingClientRect();
			if (rail) {
				left = Math.min(left, rail.left);
				right = Math.max(right, rail.right);
				top = Math.min(top, rail.top);
			}
			const items = bar.querySelectorAll('.ctl-item, .lyric-control-close');
			left = Math.min(left, items[0]?.getBoundingClientRect().left ?? left);
			right = Math.max(right, items[items.length - 1]?.getBoundingClientRect().right ?? right);
			bottom = window.innerHeight;
		}
		return e.clientX >= left - REACH && e.clientX <= right + REACH && e.clientY >= top - REACH && e.clientY <= bottom + REACH;
	}

	// (phones and tablets with no mouse attached can still report stray mouse events: ignore them)
	const hovers = (e: PointerEvent) => e.pointerType !== 'touch' && !matchMedia('(any-hover: none)').matches;
	function pointerSeen(e: PointerEvent) {
		if (!hovers(e) || drag || sizing) return;
		if (overRegion(e)) {
			inside = true;
			show();
		} else if (inside) left();
	}
	function pointerGone(e: PointerEvent) {
		if (!hovers(e) || e.relatedTarget) return; // just moving between things on the page
		left();
	}
	function left() {
		inside = false;
		hideSoon();
	}
	// a tap brings the controls up for a while
	function touched(e: PointerEvent) {
		if (e.pointerType !== 'touch' || !overRegion(e)) return;
		show();
		hideSoon(IDLE_TOUCH);
	}
	function move(e: PointerEvent) {
		moveDrag(e);
		moveSize(e);
		pointerSeen(e);
	}

	onMount(() => {
		// leaving the browser window does not always fire `pointerout` on the window
		const root = document.documentElement;
		const leave = (e: PointerEvent) => hovers(e) && left();
		root.addEventListener('pointerleave', leave);
		return () => {
			root.removeEventListener('pointerleave', leave);
			clearTimeout(hideTimer);
			cancelAnimationFrame(frame);
		};
	});

	// fade the rail in and out, and let the buttons settle in one after another
	$effect(() => {
		if (!bar) return;
		const on = visible;
		if (calm()) {
			bar.style.opacity = on ? '1' : '0';
			wasShown = on;
			return;
		}
		animate(
			bar,
			{ opacity: on ? 1 : 0, transform: on ? 'translateY(0px)' : 'translateY(10px)' },
			{ duration: 0.22, ease: 'easeOut' }
		);
		if (on && !wasShown) {
			const items = [...bar.querySelectorAll<HTMLElement>('.ctl-item, .lyric-control-close')];
			if (items.length) {
				const run = ++reveal;
				animate(
					items,
					{ opacity: [0, 1], transform: ['translateY(6px)', 'translateY(0px)'] },
					{ duration: 0.3, delay: stagger(0.03), ease: 'easeOut' }
				).finished.then(() => {
					// Motion leaves its end values behind as inline styles, which beat the CSS for
					// :hover, :active and :disabled. Hand those back once the reveal is over.
					if (run !== reveal) return;
					items.forEach((item) => {
						item.style.removeProperty('opacity');
						item.style.removeProperty('transform');
					});
				});
			}
		}
		wasShown = on;
	});

	// Drag an edge of the lyric column sideways. Width is a share of the window's inner width.
	function startDrag(e: PointerEvent, side: string) {
		if (e.pointerType === 'mouse' && e.button !== 0) return;
		const frameEl = (e.currentTarget as HTMLElement).closest('.window') as HTMLElement;
		const pad = parseFloat(getComputedStyle(frameEl).paddingLeft);
		const r = frameEl.getBoundingClientRect();
		drag = { id: e.pointerId, side, left: r.left + pad, size: r.width - 2 * pad, x: e.clientX };
		dragging = true;
		e.preventDefault();
		show();
	}
	function moveDrag(e: PointerEvent) {
		if (!drag || e.pointerId !== drag.id) return;
		drag.x = e.clientX;
		frame ||= requestAnimationFrame(applyDrag);
	}
	function applyDrag() {
		frame = 0;
		if (!drag) return;
		const { x, left, size, side } = drag;
		const center = left + size / 2;
		const px = place === 'left' ? x - left : place === 'right' ? left + size - x : 2 * (side === 'start' ? center - x : x - center);
		width = limitWidth((px / size) * 100);
	}
	function endDrag(e: PointerEvent) {
		if (drag?.id !== e.pointerId) return;
		cancelAnimationFrame(frame);
		applyDrag();
		drag = null;
		dragging = false;
		released(e);
	}
	// after either drag: put the controls away if the pointer ended up elsewhere
	function released(e: PointerEvent) {
		if (e.pointerType === 'touch') hideSoon(IDLE_TOUCH);
		else {
			inside = overRegion(e); // the handle may have been let go anywhere
			hideSoon();
		}
	}
	// Drag the grip up for bigger text, down for smaller.
	function startSize(e: PointerEvent) {
		if (e.pointerType === 'mouse' && e.button !== 0) return;
		(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
		sizing = { id: e.pointerId, y: e.clientY };
		e.preventDefault();
		show();
	}
	function moveSize(e: PointerEvent) {
		if (!sizing || e.pointerId !== sizing.id) return;
		const steps = Math.trunc((sizing.y - e.clientY) / DRAG_STEP);
		if (!steps) return;
		sizing.y -= steps * DRAG_STEP;
		onFontStep(steps);
	}
	function endSize(e: PointerEvent) {
		if (sizing?.id !== e.pointerId) return;
		sizing = null;
		released(e);
	}
	function sizeKey(e: KeyboardEvent) {
		if (e.key === 'ArrowUp') onFontStep(1);
		else if (e.key === 'ArrowDown') onFontStep(-1);
		else return;
		e.preventDefault();
	}
	function nudge(e: KeyboardEvent) {
		const step = e.shiftKey ? 4 : 1;
		if (e.key === 'ArrowUp' || e.key === 'ArrowRight') width = clampWidth(width + step);
		else if (e.key === 'ArrowDown' || e.key === 'ArrowLeft') width = clampWidth(width - step);
		else if (e.key === 'Home') width = MIN;
		else if (e.key === 'End') width = MAX;
		else return;
		e.preventDefault();
	}
</script>

<svelte:window
	onpointermove={move}
	onpointerover={pointerSeen}
	onpointerout={pointerGone}
	onpointerdown={touched}
	onpointerup={(e) => { endDrag(e); endSize(e); }}
	onpointercancel={(e) => { endDrag(e); endSize(e); }}
/>

{#snippet closeButton()}
	<button
		class="lyric-control-close"
		type="button"
		aria-label="Close lyric control"
		title="Close lyric control"
		onclick={closeLyricControl}
	>
		<svg viewBox="0 0 16 16" aria-hidden="true">
			<path d="M3 3 13 13M13 3 3 13" />
		</svg>
	</button>
{/snippet}

<div
	class="lyric-control"
	bind:this={bar}
	data-visible={visible}
	data-pos={place}
	role="toolbar"
	tabindex="-1"
	aria-label="Lyric controls"
	onfocusin={(e) => {
		// only keyboard focus keeps the controls up; a button that was just clicked stays focused
		hasFocus = (e.target as HTMLElement).matches(':focus-visible');
		if (hasFocus) show();
	}}
	onfocusout={() => {
		hasFocus = false;
		hideSoon();
	}}
>
			{#if showClose && place === 'right'}
				{@render closeButton()}
			{/if}

			<button class="ctl-item" type="button" onclick={cyclePlace} aria-label={`Lyrics position: ${place}`}>
				<svg class="large" viewBox="0 0 16 16" aria-hidden="true">
					<rect x="1.2" y="2.7" width="13.6" height="10.6" rx="2.4" fill="none" stroke="currentColor" stroke-width="1.3" />
					<rect x={place === 'left' ? 3.3 : place === 'right' ? 8.7 : 6} y="5" width="4" height="6" rx="1" fill="currentColor" />
				</svg>
				<span class="label">Position · {place}</span>
			</button>

			<button class="ctl-item" type="button" onclick={() => (lyricMode = lyricMode === 'scroll' ? 'single' : 'scroll')} aria-label={`Lyric mode: ${lyricMode}`}>
				<svg viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round">
					<path d={lyricMode === 'single' ? 'M3 8h10' : 'M4.5 4h7M3 8h10M4.5 12h7'} />
				</svg>
				<span class="label">Mode · {lyricMode}</span>
			</button>

			<button class="ctl-item" type="button" onclick={() => (lyricAnimation = lyricAnimation === 'bounce' ? 'none' : 'bounce')} aria-label={`Bounce: ${lyricAnimation === 'bounce' ? 'on' : 'off'}`} aria-pressed={lyricAnimation === 'bounce'}>
				<svg viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round">
					<g opacity={lyricAnimation === 'bounce' ? 1 : 0.5}>
						<circle cx="10" cy="6" r="4.5" />
						<path d="M6 4a4.5 4.5 0 1 0 6 6M4 6a4.5 4.5 0 1 0 6 6" />
					</g>
					{#if lyricAnimation !== 'bounce'}<path d="M2 2l12 12" />{/if}
				</svg>
				<span class="label">Bounce · {lyricAnimation === 'bounce' ? 'on' : 'off'}</span>
			</button>

			<button class="ctl-item" class:on={karaoke && hasWords} type="button" disabled={!hasWords} onclick={() => (karaoke = !karaoke)} aria-pressed={karaoke && hasWords} aria-label="Word Sync">
				<svg viewBox="0 0 16 16" aria-hidden="true" fill="currentColor">
					<!-- two rows of words, filled up to the one being sung -->
					<rect x="1" y="3.5" width="7.5" height="3.4" rx="1.7" />
					<rect x="10" y="3.5" width="5" height="3.4" rx="1.7" />
					<rect x="1" y="9.1" width="4.5" height="3.4" rx="1.7" />
					<rect x="7" y="9.1" width="8" height="3.4" rx="1.7" opacity={karaoke && hasWords ? 0.3 : 1} />
				</svg>
				<span class="label">Word Sync · {!hasWords ? 'unavailable' : karaoke ? 'on' : 'off'}</span>
			</button>

			<button
				class="ctl-item"
				class:on={hasSubs && romanizationMode !== 'off'}
				disabled={!hasSubs}
				type="button"
				onclick={() => (romanizationMode = nextInCycle(ROMANIZATION_MODES, romanizationMode))}
				aria-pressed={romanizationMode !== 'off'}
				aria-label="Translation mode"
			>
				<svg viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">
					<g opacity={hasSubs && romanizationMode === 'off' ? 0.5 : 1}>
						<path d="M1.3 3.3h8M5.3 1.4v1.9M7.6 3.3C7 6.7 4.6 9.2 1.6 10.4M3.2 5.4c1 2.3 2.8 4 5 4.9" />
						<path d="m7.8 14.6 3.4-7.8 3.4 7.8M9.1 12h4.2" />
					</g>
					{#if hasSubs && romanizationMode === 'off'}<path d="M2 14.5 14.5 2" />{/if}
				</svg>
				<span class="label">Translation · {hasSubs ? romanizationMode : 'unavailable'}</span>
			</button>

			<button
				class="ctl-item"
				type="button"
				onclick={() => (fontFamily = nextInCycle(LYRIC_FONTS, fontFamily))}
				aria-label={`Font: ${FONT_FAMILY_NAMES[fontFamily]}`}
			>
				<svg viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">
					<path d="M2.5 5V2.5h11V5M8 2.5v11M5.5 13.5h5" />
				</svg>
				<span class="label">Font · {FONT_FAMILY_NAMES[fontFamily]}</span>
			</button>

			<button
				class="ctl-item"
				type="button"
				onclick={() => (fontWeightPreset = nextInCycle(FONT_WEIGHT_PRESETS, fontWeightPreset))}
				aria-label="Font weight"
			>
				<span class="glyph" aria-hidden="true" style:font-weight={fontWeightPreset === 'thin' ? 400 : fontWeightPreset === 'regular' ? 600 : 800}>A</span>
				<span class="label">Weight · {fontWeightPreset}</span>
			</button>

			<button
				class="ctl-item"
				type="button"
				onclick={() => (colorTheme = nextInCycle(COLOR_THEMES, colorTheme))}
				aria-label={`Color theme: ${colorTheme}`}
			>
				<span class="swatch" class:dynamic={colorTheme === 'dynamic'} aria-hidden="true"></span>
				<span class="label">Color · {colorTheme}</span>
			</button>

			<button
				class="ctl-item"
				class:on={backgroundPreset !== 'none'}
				type="button"
				onclick={() => (backgroundPreset = nextInCycle(BACKGROUND_PRESETS, backgroundPreset))}
				aria-pressed={backgroundPreset !== 'none'}
				aria-label="Text background"
			>
				<svg viewBox="0 0 16 16" aria-hidden="true">
					{#if backgroundPreset !== 'none'}
						<rect x="1.5" y="1.5" width="13" height="13" rx="3.2" fill="currentColor" />
					{:else}
						<rect x="1.8" y="1.8" width="12.4" height="12.4" rx="3" fill="none" stroke="currentColor" stroke-width="1.2" stroke-dasharray="2.4 2" />
					{/if}
					<path d="M5 11.4 8 4.6l3 6.8M6.2 9h3.6" fill="none" stroke={backgroundPreset !== 'none' ? '#222' : 'currentColor'} stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
				</svg>
				<span class="label">Background · {backgroundPreset}</span>
			</button>

			{#if showClose && place !== 'right'}
				{@render closeButton()}
			{/if}

</div>

<!-- lies over the lyric column; its edges are the drag handles -->
<div class="width-guide" data-visible={open || forceVisible} style:width={`${width}%`} role="group" aria-label="Lyrics width">
	<div
		class={`font-rail ${place === 'right' ? 'at-start' : 'at-end'}`}
		class:sizing={!!sizing}
		role="group"
		aria-label="Font size"
		onfocusin={(e) => {
			hasFocus = (e.target as HTMLElement).matches(':focus-visible');
			if (hasFocus) show();
		}}
		onfocusout={() => {
			hasFocus = false;
			hideSoon();
		}}
	>
		<button class="size-btn" type="button" aria-label="Increase font size" title="Bigger text" onclick={() => onFontStep(1)}>
			<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M1 13.5 5 3l4 10.5M2.5 10h5M12.5 3v5M10 5.5h5" /></svg>
		</button>
		<button class="size-grip" type="button" aria-label="Font size: drag up or down" title="Drag or scroll to resize" onpointerdown={startSize} onkeydown={sizeKey}>
			<svg viewBox="0 0 16 16" aria-hidden="true">
				<path class="scroll-arrow" d="m4 6 4-4 4 4" />
				<path class="scroll-arrow scroll-arrow-down" d="m4 10 4 4 4-4" />
			</svg>
		</button>
		<button class="size-btn" type="button" aria-label="Decrease font size" title="Smaller text" onclick={() => onFontStep(-1)}>
			<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M1 13.5 5 3l4 10.5M2.5 10h5M10 5.5h5" /></svg>
		</button>
	</div>
	{#each place === 'left' ? ['end'] : place === 'right' ? ['start'] : ['start', 'end'] as side (side)}
		<button
			class={`edge ${side}`}
			type="button"
			aria-label={`Lyrics width, ${Math.round(width)}%`}
			onpointerdown={(e) => startDrag(e, side)}
			onkeydown={nudge}
			onfocus={(e) => {
				hasFocus = e.currentTarget.matches(':focus-visible');
				if (hasFocus) show();
			}}
			onblur={() => {
				hasFocus = false;
				hideSoon();
			}}
		></button>
	{/each}
</div>

<style>
	.lyric-control {
		z-index: 20;
		display: flex;
		justify-content: center;
		align-items: center;
		gap: 8px;
		pointer-events: none;
	}
	.lyric-control[data-pos='left'] { justify-content: flex-start; }
	.lyric-control[data-pos='right'] { justify-content: flex-end; }
	.lyric-control[data-visible='false'] { opacity: 0; }
	.lyric-control[data-visible='true'] .ctl-item,
	.lyric-control[data-visible='true'] .lyric-control-close { pointer-events: auto; }

	.ctl-item {
		position: relative;
		display: inline-flex;
		align-items: center;
		justify-content: center;
		flex: 0 0 auto;
		/* a circle reads smaller than the square cover, so it gets 10% extra */
		width: calc(var(--dock-h) * 1.1);
		height: calc(var(--dock-h) * 1.1);
		padding: 0;
		border-radius: 50%;
		border: 1px solid rgba(255, 255, 255, 0.18);
		background: rgba(17, 17, 17, 0.97);
		color: rgba(255, 255, 255, 0.82);
		cursor: pointer;
		font: inherit;
		-webkit-tap-highlight-color: transparent;
		transition:
			background 0.18s,
			border-color 0.18s,
			color 0.18s,
			transform 0.18s;
	}
	.ctl-item:disabled > :not(.label) {
		opacity: 0.35;
	}
	.ctl-item:hover:not(:disabled) {
		background: rgba(52, 52, 52, 0.99);
		border-color: rgba(255, 255, 255, 0.3);
		color: #fff;
		transform: translateY(-1px);
	}
	.ctl-item:active {
		transform: scale(0.94);
	}
	.ctl-item:focus-visible {
		outline: 2px solid rgba(255, 255, 255, 0.7);
		outline-offset: 2px;
	}
	.ctl-item:disabled {
		border-style: dashed;
		cursor: default;
	}
	.ctl-item.on {
		background: rgba(255, 255, 255, 0.18);
		border-color: rgba(255, 255, 255, 0.5);
		color: #fff;
	}
	.ctl-item svg {
		display: block;
		width: clamp(13px, 0.9vw, 16px);
		height: clamp(13px, 0.9vw, 16px);
		pointer-events: none;
	}
	.ctl-item svg.large {
		width: clamp(16px, 1.15vw, 20px);
		height: clamp(16px, 1.15vw, 20px);
	}
	.swatch {
		width: 14px;
		height: 14px;
		border-radius: 50%;
		background: var(--ink);
		border: 3px solid var(--text-bg);
		box-sizing: content-box;
		scale: 0.85;
	}
	.swatch.dynamic {
		outline: 1px dashed var(--ink);
		outline-offset: 1px;
	}
	.glyph {
		font-size: clamp(11px, 0.8vw, 13px);
		font-weight: 600;
		line-height: 1;
		letter-spacing: -0.02em;
		pointer-events: none;
	}

	.label {
		position: absolute;
		bottom: calc(100% + 10px);
		left: 50%;
		z-index: 5;
		transform: translateX(-50%) translateY(4px);
		padding: 3px 7px;
		border-radius: 6px;
		background: rgba(12, 12, 12, 0.98);
		border: 1px solid rgba(255, 255, 255, 0.12);
		color: rgba(255, 255, 255, 0.94);
		font-size: 10px;
		font-weight: 600;
		white-space: nowrap;
		opacity: 0;
		pointer-events: none;
		transition:
			opacity 0.15s,
			transform 0.15s;
	}
	.ctl-item:hover .label,
	.ctl-item:focus-visible .label {
		opacity: 1;
		transform: translateX(-50%) translateY(0);
	}

	/* bare X icon on the outer end of the lyric control bar while latched from the tray */
	.lyric-control-close {
		flex: 0 0 auto;
		display: inline-grid;
		place-items: center;
		width: var(--dock-h);
		height: var(--dock-h);
		padding: 0;
		border: 0;
		background: none;
		color: rgba(255, 255, 255, 0.78);
		filter: drop-shadow(0 1px 3px rgba(0, 0, 0, 0.85));
		cursor: pointer;
		pointer-events: none;
		-webkit-tap-highlight-color: transparent;
		transition:
			color 0.18s,
			opacity 0.18s,
			transform 0.18s;
	}
	.lyric-control-close:hover {
		color: #fff;
		transform: scale(1.12);
	}
	.lyric-control-close:active {
		transform: scale(0.92);
	}
	.lyric-control-close:focus-visible {
		outline: 2px solid rgba(255, 255, 255, 0.7);
		outline-offset: 2px;
		border-radius: 6px;
	}
	.lyric-control-close svg {
		display: block;
		width: clamp(16px, 1.05vw, 19px);
		height: clamp(16px, 1.05vw, 19px);
		fill: none;
		stroke: currentColor;
		stroke-width: 1.9;
		stroke-linecap: round;
		pointer-events: none;
	}

	/* width guide: a dashed line on each outer edge, dragged sideways */
	.width-guide {
		z-index: 10;
		pointer-events: none;
		transition: opacity 0.2s;
	}
	.width-guide[data-visible='false'] { opacity: 0; }
	.font-rail {
		position: absolute;
		z-index: 1;
		/* stays clear of the width grip on short windows */
		top: min(50%, calc(76% - 72px));
		translate: 0 -50%;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 14px;
		color: #fff;
		filter: drop-shadow(0 1px 3px rgba(0, 0, 0, 0.85));
		opacity: 0;
		transition: opacity 0.3s ease;
	}
	/* beside the dashed line, not on it */
	.font-rail.at-end { right: -36px; }
	.font-rail.at-start { left: -36px; }
	.width-guide[data-visible='true'] .font-rail { opacity: 1; }
	.width-guide[data-visible='true'] .font-rail button { pointer-events: auto; }
	.font-rail button {
		display: grid;
		place-items: center;
		width: 26px;
		height: 26px;
		padding: 0;
		border: 0;
		border-radius: 6px;
		background: none;
		color: inherit;
		opacity: 0.75;
		cursor: pointer;
		pointer-events: none;
		transition: opacity 0.18s, scale 0.18s;
		-webkit-tap-highlight-color: transparent;
	}
	.font-rail button:hover, .font-rail.sizing .size-grip { opacity: 1; scale: 1.15; }
	.font-rail button:active { scale: 0.95; }
	.font-rail button:focus-visible { outline: 2px solid #fff; }
	.font-rail .size-grip { cursor: ns-resize; touch-action: none; }
	.font-rail .size-btn { position: relative; width: 16px; height: 16px; border-radius: 4px; }
	.font-rail .size-btn::after { content: ''; position: absolute; inset: -6px; } /* easier to hit */
	.font-rail .size-btn svg { width: 11px; height: 11px; stroke-width: 1.8; }
	.font-rail svg { width: 18px; height: 18px; overflow: visible; fill: none; stroke: currentColor; stroke-width: 1.5; stroke-linecap: round; stroke-linejoin: round; }
	.sizing .scroll-arrow { animation-play-state: paused; }
	.scroll-arrow { animation: scroll-nudge 1.35s ease-in-out infinite; }
	.scroll-arrow-down { animation-delay: 0.18s; }
	@keyframes scroll-nudge {
		0%, 100% { opacity: 0.38; translate: 0 0; }
		50% { opacity: 1; translate: 0 2px; }
	}
	.edge {
		position: absolute;
		top: 0;
		bottom: 0;
		width: 20px;
		padding: 0;
		border: 0;
		background: none;
		cursor: ew-resize;
		touch-action: none;
		pointer-events: auto;
	}
	.width-guide[data-visible='false'] .edge { pointer-events: none; }
	.edge.start { left: -10px; }
	.edge.end { right: -10px; }
	.edge::before,
	.edge::after {
		content: '';
		position: absolute;
		left: 50%;
		translate: -50% 0;
		border-radius: 6px;
	}
	.edge::before {
		top: 0;
		bottom: 0;
		width: 1px;
		background: repeating-linear-gradient(to top, rgba(255, 255, 255, 0.5) 0 5px, transparent 5px 10px);
		mask-image: linear-gradient(to top, #000 15%, transparent);
	}
	.edge::after { top: calc(76% - 18px); width: 6px; height: 36px; background: rgba(235, 235, 235, 0.9); }
	.edge:focus-visible::after { outline: 2px solid #fff; outline-offset: 2px; }

	@media (max-width: 640px) {
		.lyric-control {
			gap: 4px;
		}
		.label {
			display: none;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.ctl-item,
		.label,
		.font-rail {
			transition: none;
		}
		.scroll-arrow { animation: none; }
	}
</style>
