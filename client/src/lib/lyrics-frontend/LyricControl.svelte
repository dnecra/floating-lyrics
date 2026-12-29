<script lang="ts">
	import { animate, stagger } from 'motion';
	import { onMount } from 'svelte';
	import { clampWidth as limitWidth, WIDTH_DEFAULT, WIDTH_MAX, WIDTH_MIN } from './lyric-limits';
	import {
		BACKGROUND_PRESETS,
		COLOR_THEMES,
		FONT_WEIGHT_PRESETS,
		LYRIC_ANIMATIONS,
		LYRIC_FONTS,
		FONT_FAMILY_NAMES,
		ROMANIZATION_MODES,
		nextInCycle
	} from './settings.svelte';
	import type {
		LyricMode,
		LyricAnimation,
		BackgroundPreset,
		ColorTheme,
		FontWeightPreset,
		Place,
		VerticalPlace,
		RomanizationMode,
		LyricFont
	} from './types';

	type Props = {
		romanizationMode?: RomanizationMode;
		fontWeightPreset?: FontWeightPreset;
		fontFamily?: LyricFont;
		backgroundPreset?: BackgroundPreset;
		place?: Place;
		vpos?: VerticalPlace;
		colorTheme?: ColorTheme;
		width?: number;
		/** Whether the button bar is showing. The page uses it to move the song info out of the way. */
		visible?: boolean;
		/** Keeps the bar open regardless of hover (the Alt+Shift+F hold). */
		forceVisible?: boolean;
		/** Shows the bare X close icon on the outer end while Lyric Control is latched from the tray. */
		showClose?: boolean;
		closeLyricControl?: () => void;
		hasSubs?: boolean;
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
		vpos = $bindable<VerticalPlace>('bottom'),
		width = $bindable(WIDTH_DEFAULT),
		visible = $bindable(false),
		forceVisible = false,
		showClose = false,
		closeLyricControl = () => {},
		hasSubs = false,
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

	const ANIMATION_LABELS: Record<LyricAnimation, string> = {
		bounce: 'word bounce',
		float: 'gentle float',
		wave: 'tilt wave',
		elastic: 'elastic pop',
		none: 'off'
	};
	const BG_LABELS: Record<BackgroundPreset, string> = {
		none: 'off',
		half: 'half',
		solid: 'solid'
	};

	function cyclePlace() {
		place = PLACES[(PLACES.indexOf(place) + 1) % PLACES.length];
	}
	function toggleVpos() {
		vpos = vpos === 'bottom' ? 'top' : 'bottom';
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

	// The controls open from the lyric region (where the lyrics rest). Once open, the path
	// to the buttons counts too, so the pointer can travel there without losing them.
	const REACH = 24; // px of slack around the region
	function overRegion(e: PointerEvent): boolean {
		if (e.target instanceof Element && e.target.closest('.ctl-item, .lyric-control-close, .edge, .font-rail')) return true;
		const region = document.querySelector<HTMLElement>('.deck:not([inert]) .lyric-region');
		const box = region?.getBoundingClientRect();
		let area: { left: number; right: number; top: number; bottom: number };
		if (box && region?.childElementCount) {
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
			const rail = document.querySelector('.font-rail')?.getBoundingClientRect();
			if (rail) {
				left = Math.min(left, rail.left);
				right = Math.max(right, rail.right);
				top = Math.min(top, rail.top);
				bottom = Math.max(bottom, rail.bottom);
			}
			const items = bar.querySelectorAll('.ctl-item, .lyric-control-close');
			left = Math.min(left, items[0]?.getBoundingClientRect().left ?? left);
			right = Math.max(right, items[items.length - 1]?.getBoundingClientRect().right ?? right);
			if (vpos === 'top') top = 0;
			else bottom = window.innerHeight;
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
		const dy = vpos === 'top' ? -10 : 10;
		const itemDy = vpos === 'top' ? -6 : 6;
		if (calm()) {
			bar.style.opacity = on ? '1' : '0';
			wasShown = on;
			return;
		}
		animate(
			bar,
			{ opacity: on ? 1 : 0, transform: on ? 'translateY(0px)' : `translateY(${dy}px)` },
			{ duration: 0.22, ease: 'easeOut' }
		);
		if (on && !wasShown) {
			const items = [...bar.querySelectorAll<HTMLElement>('.ctl-item, .lyric-control-close')];
			if (items.length) {
				const run = ++reveal;
				animate(
					items,
					{ opacity: [0, 1], transform: [`translateY(${itemDy}px)`, 'translateY(0px)'] },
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
		<svg viewBox="0 0 20 20" aria-hidden="true">
			<path d="M5 5 15 15M15 5 5 15" />
		</svg>
	</button>
{/snippet}

<div
	class="lyric-control"
	bind:this={bar}
	data-visible={visible}
	data-pos={place}
	data-vpos={vpos}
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

	<!-- Horizontal Position: 3 sleek alignment bars -->
	<button class="ctl-item" type="button" onclick={cyclePlace} aria-label={`Horizontal position: ${place}`}>
		<svg viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round">
			{#if place === 'left'}
				<path d="M3.5 5.5h11M3.5 10h13M3.5 14.5h8" />
			{:else if place === 'right'}
				<path d="M5.5 5.5h11M3.5 10h13M8.5 14.5h8" />
			{:else}
				<path d="M4.5 5.5h11M3.5 10h13M6 14.5h8" />
			{/if}
		</svg>
		<span class="label">Position · {place}</span>
	</button>

	<!-- Vertical Position: top vs bottom dock anchor -->
	<button class="ctl-item" type="button" onclick={toggleVpos} aria-label={`Vertical position: ${vpos}`}>
		<svg viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">
			<rect x="3" y="3" width="14" height="14" rx="3.2" opacity="0.55" />
			{#if vpos === 'top'}
				<rect x="5.5" y="5.5" width="9" height="2.6" rx="1.2" fill="currentColor" stroke="none" />
				<path d="M10 10.5v3.5m-2-1.8 2 2 2-2" />
			{:else}
				<rect x="5.5" y="11.9" width="9" height="2.6" rx="1.2" fill="currentColor" stroke="none" />
				<path d="M10 9.5V6m-2 1.8 2-2 2 2" />
			{/if}
		</svg>
		<span class="label">Anchor · {vpos}</span>
	</button>

	<!-- Lyric Mode: multi-line scroll vs single spotlight line -->
	<button class="ctl-item" type="button" onclick={() => (lyricMode = lyricMode === 'scroll' ? 'single' : 'scroll')} aria-label={`Lyric mode: ${lyricMode}`}>
		<svg viewBox="0 0 20 20" aria-hidden="true">
			{#if lyricMode === 'single'}
				<rect x="2.5" y="8.4" width="15" height="3.2" rx="1.6" fill="currentColor" />
				<rect x="6" y="4.2" width="8" height="1.5" rx="0.75" fill="currentColor" opacity="0.22" />
				<rect x="6" y="14.3" width="8" height="1.5" rx="0.75" fill="currentColor" opacity="0.22" />
			{:else}
				<rect x="4.5" y="4" width="11" height="2.2" rx="1.1" fill="currentColor" opacity="0.45" />
				<rect x="2.5" y="8.7" width="15" height="2.6" rx="1.3" fill="currentColor" />
				<rect x="4.5" y="13.8" width="11" height="2.2" rx="1.1" fill="currentColor" opacity="0.45" />
			{/if}
		</svg>
		<span class="label">Mode · {lyricMode}</span>
	</button>

	<!-- Animation Preset: bounce / float / wave / bloom / none -->
	<button
		class="ctl-item"
		class:on={lyricAnimation !== 'none'}
		type="button"
		onclick={() => (lyricAnimation = nextInCycle(LYRIC_ANIMATIONS, lyricAnimation))}
		aria-label={`Animation: ${ANIMATION_LABELS[lyricAnimation]}`}
		aria-pressed={lyricAnimation !== 'none'}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round">
			{#if lyricAnimation === 'bounce'}
				<path d="M3 15.5h14" opacity="0.4" />
				<path d="M4.5 13c1.6-4.8 3.3-7 5.5-7s3.9 2.2 5.5 7" />
				<circle cx="10" cy="6" r="2.1" fill="currentColor" stroke="none" />
			{:else if lyricAnimation === 'float'}
				<path d="M3.5 12.5c2.2-1.8 4.2-1.8 6.5 0s4.3 1.8 6.5 0" opacity="0.55" />
				<path d="M4.5 8c2-1.8 3.8-1.8 5.5 0s3.5 1.8 5.5 0" />
				<circle cx="10" cy="4.2" r="1.4" fill="currentColor" stroke="none" />
			{:else if lyricAnimation === 'wave'}
				<path d="M2.5 10c1.4-4.5 3.1-4.5 4.5 0s3.1 4.5 4.5 0 3.1-4.5 4.5 0" />
				<circle cx="16.8" cy="10" r="1.4" fill="currentColor" stroke="none" />
			{:else if lyricAnimation === 'elastic'}
				<path d="M4 6.5c3.5-2.5 8.5-2.5 12 0" />
				<path d="M4 13.5c3.5 2.5 8.5 2.5 12 0" />
				<ellipse cx="10" cy="10" rx="3.4" ry="2.1" fill="currentColor" stroke="none" />
			{:else}
				<circle cx="10" cy="10" r="5" opacity="0.4" />
				<path d="M4 16 16 4" />
			{/if}
		</svg>
		<span class="label">Animation · {ANIMATION_LABELS[lyricAnimation]}</span>
	</button>

	<!-- Translation / Romanization -->
	<button
		class="ctl-item"
		class:on={hasSubs && romanizationMode !== 'off'}
		disabled={!hasSubs}
		type="button"
		onclick={() => (romanizationMode = nextInCycle(ROMANIZATION_MODES, romanizationMode))}
		aria-pressed={romanizationMode !== 'off'}
		aria-label="Translation mode"
	>
		<svg viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round">
			<g opacity={hasSubs && romanizationMode === 'off' ? 0.42 : 1}>
				<path d="M3 5.2h7.4M6.7 3.4v1.8M9 5.2c-.6 3-2.7 5.4-5.5 6.5M4.8 7.5c.9 1.9 2.3 3.3 4.2 4.1" />
				<path d="m10.8 16.5 3.1-7.4 3.1 7.4M11.9 14h4" />
			</g>
			{#if hasSubs && romanizationMode === 'off'}
				<path d="M3.5 16.5 16.5 3.5" />
			{/if}
		</svg>
		<span class="label">Translation · {hasSubs ? romanizationMode : 'unavailable'}</span>
	</button>

	<!-- Font Family -->
	<button
		class="ctl-item"
		type="button"
		onclick={() => (fontFamily = nextInCycle(LYRIC_FONTS, fontFamily))}
		aria-label={`Font: ${FONT_FAMILY_NAMES[fontFamily]}`}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round">
			{#if fontFamily === 'geist-mono'}
				<path d="M5.5 4.5 3 10l2.5 5.5M14.5 4.5 17 10l-2.5 5.5M8.2 7h3.6M10 7v6.2M8.6 13.2h2.8" />
			{:else}
				<path d="M3.5 14.5 7 5.5l3.5 9M4.7 11.7h4.6" />
				<path d="M16.5 11.4v3.1m0-1.9a2.1 2.1 0 1 0 0 1.4" />
			{/if}
		</svg>
		<span class="label">Font · {FONT_FAMILY_NAMES[fontFamily]}</span>
	</button>

	<!-- Font Weight: stepped visual gauge -->
	<button
		class="ctl-item"
		type="button"
		onclick={() => (fontWeightPreset = nextInCycle(FONT_WEIGHT_PRESETS, fontWeightPreset))}
		aria-label={`Font weight: ${fontWeightPreset}`}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round">
			<path
				d="M6.2 13.5 10 4.5l3.8 9M7.5 10.7h5"
				stroke-width={fontWeightPreset === 'thin' ? 1.2 : fontWeightPreset === 'regular' ? 1.85 : 2.6}
			/>
			<circle cx="6.8" cy="16.5" r="1.1" fill="currentColor" stroke="none" />
			<circle cx="10" cy="16.5" r="1.1" fill="currentColor" stroke="none" opacity={fontWeightPreset === 'thin' ? 0.25 : 1} />
			<circle cx="13.2" cy="16.5" r="1.1" fill="currentColor" stroke="none" opacity={fontWeightPreset === 'bold' ? 1 : 0.25} />
		</svg>
		<span class="label">Weight · {fontWeightPreset}</span>
	</button>

	<!-- Color Theme -->
	<button
		class="ctl-item"
		type="button"
		onclick={() => (colorTheme = nextInCycle(COLOR_THEMES, colorTheme))}
		aria-label={`Color theme: ${colorTheme}`}
	>
		<span class="swatch" class:dynamic={colorTheme === 'dynamic'} aria-hidden="true"></span>
		<span class="label">Color · {colorTheme}</span>
	</button>

	<!-- Text Background: off / half-transparent / solid -->
	<button
		class="ctl-item"
		class:on={backgroundPreset !== 'none'}
		type="button"
		onclick={() => (backgroundPreset = nextInCycle(BACKGROUND_PRESETS, backgroundPreset))}
		aria-pressed={backgroundPreset !== 'none'}
		aria-label={`Text background: ${BG_LABELS[backgroundPreset]}`}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true">
			{#if backgroundPreset === 'solid'}
				<rect x="2.5" y="3.5" width="15" height="13" rx="3.6" fill="currentColor" />
				<path d="M7 13.3 10 6.5l3 6.8M8.1 11h3.8" fill="none" stroke="#141414" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" />
			{:else if backgroundPreset === 'half'}
				<rect x="2.5" y="3.5" width="15" height="13" rx="3.6" fill="currentColor" fill-opacity="0.32" stroke="currentColor" stroke-width="1.45" />
				<path d="M7 13.3 10 6.5l3 6.8M8.1 11h3.8" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
			{:else}
				<rect x="2.8" y="3.8" width="14.4" height="12.4" rx="3.4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="2.6 2.2" opacity="0.65" />
				<path d="M7 13.3 10 6.5l3 6.8M8.1 11h3.8" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" />
			{/if}
		</svg>
		<span class="label">Background · {BG_LABELS[backgroundPreset]}</span>
	</button>

	{#if showClose && place !== 'right'}
		{@render closeButton()}
	{/if}
</div>

<!-- lies over the lyric column; its edges are the drag handles -->
<div class="width-guide" data-visible={open || forceVisible} data-vpos={vpos} style:width={`${width}%`} role="group" aria-label="Lyrics width">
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
			<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M10 4v12M4 10h12" /></svg>
		</button>
		<button class="size-grip" type="button" aria-label="Font size: drag up or down" title="Drag or scroll to resize" onpointerdown={startSize} onkeydown={sizeKey}>
			<svg viewBox="0 0 20 20" aria-hidden="true">
				<path class="scroll-arrow" d="m6 7.5 4-4 4 4" />
				<path class="scroll-arrow scroll-arrow-down" d="m6 12.5 4 4 4-4" />
			</svg>
		</button>
		<button class="size-btn" type="button" aria-label="Decrease font size" title="Smaller text" onclick={() => onFontStep(-1)}>
			<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M4 10h12" /></svg>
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
		border: 1px solid rgba(255, 255, 255, 0.16);
		background: rgba(18, 18, 18, 0.94);
		color: rgba(255, 255, 255, 0.84);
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
		background: rgba(52, 52, 52, 0.98);
		border-color: rgba(255, 255, 255, 0.32);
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
		background: rgba(255, 255, 255, 0.16);
		border-color: rgba(255, 255, 255, 0.45);
		color: #fff;
	}
	.ctl-item svg {
		display: block;
		width: clamp(15px, 1.02vw, 18px);
		height: clamp(15px, 1.02vw, 18px);
		pointer-events: none;
	}
	.swatch {
		width: 14px;
		height: 14px;
		border-radius: 50%;
		background: var(--ink);
		border: 3px solid var(--text-bg);
		box-sizing: content-box;
		scale: 0.85;
		box-shadow: 0 0 0 1px rgba(255, 255, 255, 0.25);
	}
	.swatch.dynamic {
		background: conic-gradient(from 45deg, #f472b6, #fbbf24, #34d399, #60a5fa, #a78bfa, #f472b6);
		border-color: #141414;
		box-shadow: 0 0 0 1px rgba(255, 255, 255, 0.45);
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
	.lyric-control[data-vpos='top'] .label {
		bottom: auto;
		top: calc(100% + 10px);
		transform: translateX(-50%) translateY(-4px);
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
		width: clamp(16px, 1.08vw, 20px);
		height: clamp(16px, 1.08vw, 20px);
		fill: none;
		stroke: currentColor;
		stroke-width: 1.85;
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
	.width-guide[data-vpos='top'] .font-rail {
		top: max(50%, calc(24% + 72px));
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
		opacity: 0.78;
		cursor: pointer;
		pointer-events: none;
		transition: opacity 0.18s, scale 0.18s;
		-webkit-tap-highlight-color: transparent;
	}
	.font-rail button:hover, .font-rail.sizing .size-grip { opacity: 1; scale: 1.15; }
	.font-rail button:active { scale: 0.95; }
	.font-rail button:focus-visible { outline: 2px solid #fff; }
	.font-rail .size-grip { cursor: ns-resize; touch-action: none; }
	.font-rail .size-btn { position: relative; width: 18px; height: 18px; border-radius: 4px; }
	.font-rail .size-btn::after { content: ''; position: absolute; inset: -6px; } /* easier to hit */
	.font-rail .size-btn svg { width: 13px; height: 13px; stroke-width: 1.9; }
	.font-rail svg { width: 18px; height: 18px; overflow: visible; fill: none; stroke: currentColor; stroke-width: 1.7; stroke-linecap: round; stroke-linejoin: round; }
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
	.width-guide[data-vpos='top'] .edge::before {
		mask-image: linear-gradient(to bottom, #000 15%, transparent);
	}
	.edge::after { top: calc(76% - 18px); width: 6px; height: 36px; background: rgba(235, 235, 235, 0.9); }
	.width-guide[data-vpos='top'] .edge::after { top: calc(24% - 18px); }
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
		.font-rail,
		.lyric-control-close {
			transition: none;
		}
		.scroll-arrow { animation: none; }
	}
</style>
