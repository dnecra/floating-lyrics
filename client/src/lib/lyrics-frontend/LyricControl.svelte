<script lang="ts">
	import { animate, stagger } from 'motion';
	import { onMount, tick } from 'svelte';
	import { cubicIn, cubicOut } from 'svelte/easing';
	import { fly } from 'svelte/transition';
	import { clampWidth as limitWidth, WIDTH_DEFAULT, WIDTH_MAX, WIDTH_MIN } from './lyric-limits';
	import {
		BACKGROUND_PRESETS,
		COLOR_THEMES,
		FONT_WEIGHT_PRESETS,
		LYRIC_ANIMATIONS,
		LYRIC_FONTS,
		LYRIC_MODES,
		FONT_FAMILY_CSS,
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
		/** Shows the top-right "Close App" button when running inside the Tauri desktop wrapper. */
		showQuitApp?: boolean;
		quitApp?: () => void;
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
		showQuitApp = false,
		quitApp = () => {},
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
	const calm = () => matchMedia('(prefers-reduced-motion: reduce)').matches;

	const ANCHOR_SPOTS: readonly { id: string; label: string; place: Place; vpos: VerticalPlace }[] = [
		{ id: 'top-left', label: 'Top left', place: 'left', vpos: 'top' },
		{ id: 'top-center', label: 'Top center', place: 'middle', vpos: 'top' },
		{ id: 'top-right', label: 'Top right', place: 'right', vpos: 'top' },
		{ id: 'middle-center', label: 'Middle center', place: 'middle', vpos: 'center' },
		{ id: 'bottom-left', label: 'Bottom left', place: 'left', vpos: 'bottom' },
		{ id: 'bottom-center', label: 'Bottom middle', place: 'middle', vpos: 'bottom' },
		{ id: 'bottom-right', label: 'Bottom right', place: 'right', vpos: 'bottom' }
	];

	const MODE_LABELS: Record<LyricMode, string> = {
		scroll: 'Scroll',
		focus: 'Focus',
		single: 'Single'
	};
	const ANIMATION_LABELS: Record<LyricAnimation, string> = {
		bounce: 'word bounce',
		wave: 'tilt wave',
		slide: 'slide up',
		none: 'off'
	};
	const BG_LABELS: Record<BackgroundPreset, string> = {
		none: 'off',
		half: 'half',
		solid: 'solid'
	};

	// Smoothly animates an auto-fit pill text slot whenever its displayed label changes.
	function smoothWidth(node: HTMLElement, value: string) {
		let last = value;
		let lastWidth = 0;
		let anim: Animation | undefined;
		const readMeasure = () => {
			const measure = node.querySelector<HTMLElement>('.pill-measure');
			return measure ? measure.getBoundingClientRect().width : node.scrollWidth;
		};
		const observer = new ResizeObserver(() => {
			if (anim?.playState !== 'running') {
				const w = node.getBoundingClientRect().width;
				if (w > 0) lastWidth = w;
			}
		});
		observer.observe(node);
		return {
			update(next: string) {
				if (next === last) return;
				last = next;
				if (calm()) {
					lastWidth = readMeasure();
					return;
				}
				const from =
					anim?.playState === 'running' ? node.getBoundingClientRect().width : lastWidth;
				anim?.cancel();
				void tick().then(() => {
					const to = readMeasure();
					lastWidth = to;
					if (!(from > 0) || !(to > 0) || Math.abs(to - from) < 0.5) return;
					anim = node.animate([{ width: `${from}px` }, { width: `${to}px` }], {
						duration: 280,
						easing: 'cubic-bezier(0.22, 1, 0.36, 1)'
					});
				});
			},
			destroy() {
				observer.disconnect();
				anim?.cancel();
			}
		};
	}

	function selectAnchor(nextPlace: Place, nextVpos: VerticalPlace) {
		place = nextPlace;
		vpos = nextVpos;
	}
	function clampWidth(value: number) {
		return Math.round(limitWidth(value));
	}

	let bar: HTMLElement;
	let dragging = $state(false);
	let open = $state(false); // the controls are up (the width guide follows this)
	// Active lyric feathered-circle backdrop geometry (viewport px), tracked to the
	// actual rendered lyric bounds while the controls are visible.
	let halo = $state<{ x: number; y: number; size: number } | null>(null);
	// while a width handle is dragged, the bar hands its spot back to the song info
	$effect.pre(() => {
		visible = (open || forceVisible) && !dragging;
	});

	function measureLyricHalo() {
		const region = document.querySelector<HTMLElement>('.deck:not([inert]) .lyric-region');
		const stage = region?.closest<HTMLElement>('.lyric-container');
		const guide = document.querySelector<HTMLElement>('.width-guide');
		const vw = window.innerWidth;
		const vh = window.innerHeight;
		if (!vw || !vh) return;

		let left: number;
		let right: number;
		let top: number;
		let bottom: number;

		const regionBox = region?.getBoundingClientRect();
		const stageBox = stage?.getBoundingClientRect();
		const dsTop = region?.dataset.top != null ? Number(region.dataset.top) : NaN;
		const dsBottom = region?.dataset.bottom != null ? Number(region.dataset.bottom) : NaN;

		if (
			region &&
			regionBox &&
			stageBox &&
			region.childElementCount > 0 &&
			Number.isFinite(dsTop) &&
			Number.isFinite(dsBottom) &&
			dsBottom > dsTop
		) {
			top = stageBox.top + dsTop;
			bottom = stageBox.top + dsBottom;

			// Measure the actual horizontal span of the currently visible lyric words
			// so the feathered circle stays centered on the real text even when the
			// lyric column width is wider than the active lines.
			let wordLeft = Infinity;
			let wordRight = -Infinity;
			const visibleLines = region.querySelectorAll<HTMLElement>(
				".line[data-look='active']:not(.past-blank):not(.spent):not(.held), " +
					".line[data-look='near']:not(.past-blank):not(.spent):not(.held), " +
					".line[data-look='browsing']:not(.past-blank):not(.spent):not(.held)"
			);
			for (const line of visibleLines) {
				const words = line.querySelectorAll<HTMLElement>('.word');
				for (const w of words) {
					const r = w.getBoundingClientRect();
					if (r.width > 0 && r.height > 0) {
						if (r.left < wordLeft) wordLeft = r.left;
						if (r.right > wordRight) wordRight = r.right;
					}
				}
			}
			if (Number.isFinite(wordLeft) && Number.isFinite(wordRight) && wordRight > wordLeft) {
				left = Math.max(regionBox.left, wordLeft);
				right = Math.min(regionBox.right, wordRight);
			} else {
				left = regionBox.left;
				right = regionBox.right;
			}
		} else if (guide) {
			const g = guide.getBoundingClientRect();
			left = g.left;
			right = g.right;
			const fallbackH = Math.min(240, g.height * 0.35);
			if (vpos === 'top') {
				top = g.top;
				bottom = g.top + fallbackH;
			} else if (vpos === 'center') {
				top = vh / 2 - fallbackH / 2;
				bottom = vh / 2 + fallbackH / 2;
			} else {
				bottom = g.bottom;
				top = g.bottom - fallbackH;
			}
		} else {
			return;
		}

		const cx = (left + right) / 2;
		const cy = (top + bottom) / 2;
		const w = Math.max(120, right - left);
		const h = Math.max(80, bottom - top);
		const size = Math.min(
			Math.max(760, Math.hypot(w, h) * 2.6),
			Math.max(vw * 1.35, vh * 1.55)
		);
		halo = { x: cx, y: cy, size };
	}

	$effect(() => {
		const active = open || forceVisible;
		if (!active) return;

		let raf = 0;
		const schedule = () => {
			if (raf) return;
			raf = requestAnimationFrame(() => {
				raf = 0;
				measureLyricHalo();
			});
		};

		measureLyricHalo();
		schedule();

		const win = bar?.closest<HTMLElement>('.window');
		const mo = win ? new MutationObserver(schedule) : null;
		if (win && mo) {
			mo.observe(win, {
				subtree: true,
				childList: true,
				attributes: true,
				attributeFilter: ['data-top', 'data-bottom', 'data-look']
			});
		}

		const ro = new ResizeObserver(schedule);
		if (win) ro.observe(win);
		const guide = document.querySelector<HTMLElement>('.width-guide');
		if (guide) ro.observe(guide);

		window.addEventListener('resize', schedule);
		return () => {
			cancelAnimationFrame(raf);
			mo?.disconnect();
			ro.disconnect();
			window.removeEventListener('resize', schedule);
		};
	});

	$effect(() => {
		const active = open || forceVisible;
		void place;
		void vpos;
		void width;
		void lyricMode;
		if (!active) return;
		const raf = requestAnimationFrame(() => measureLyricHalo());
		return () => cancelAnimationFrame(raf);
	});
	let inside = false; // a mouse or pen is somewhere over the page
	let hasFocus = false; // keyboard focus is on a control
	let suppressHoverUntil = 0; // ignore trailing hover events right after closing/releasing controls
	let hideTimer: ReturnType<typeof setTimeout> | undefined;
	let wasShown = false;
	let wasForced = false;
	let reveal = 0; // which button reveal is the latest
	let drag: { id: number; side: string; left: number; size: number; x: number } | null = null;
	let frame = 0;
	const DRAG_STEP = 18; // px of vertical drag per font step
	let sizing = $state<{ id: number; y: number } | null>(null); // the size grip is held

	function dismiss() {
		clearTimeout(hideTimer);
		inside = false;
		hasFocus = false;
		open = false;
		suppressHoverUntil = performance.now() + 350;
		if (document.activeElement instanceof HTMLElement && bar?.contains(document.activeElement)) {
			document.activeElement.blur();
		}
	}
	function handleClose(e: MouseEvent) {
		e.stopPropagation();
		dismiss();
		closeLyricControl();
	}
	// When tray-latched Lyric Control or Alt+Shift+F ends, click-through turns back
	// on so the webview never receives a pointerleave; clear local hover state so
	// the controls cannot stay stuck open.
	$effect(() => {
		const forced = forceVisible;
		if (wasForced && !forced) dismiss();
		wasForced = forced;
	});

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
		if (e.target instanceof Element && e.target.closest('.ctl-item, .lyric-control-close, .edge, .font-rail, .anchor-btn, .quit-app-btn')) return true;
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
			else if (vpos === 'bottom') bottom = window.innerHeight;
			else {
				const barBox = bar.getBoundingClientRect();
				top = Math.min(top, barBox.top);
				bottom = Math.max(bottom, barBox.bottom);
			}
		}
		return e.clientX >= left - REACH && e.clientX <= right + REACH && e.clientY >= top - REACH && e.clientY <= bottom + REACH;
	}

	// (phones and tablets with no mouse attached can still report stray mouse events: ignore them)
	const hovers = (e: PointerEvent) => e.pointerType !== 'touch' && !matchMedia('(any-hover: none)').matches;
	function pointerSeen(e: PointerEvent) {
		if (!hovers(e) || drag || sizing || performance.now() < suppressHoverUntil) return;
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
		if (e.pointerType !== 'touch' || performance.now() < suppressHoverUntil || !overRegion(e)) return;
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
		onclick={handleClose}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M5 5l10 10M15 5 5 15" /></svg>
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

	<!-- Lyric Mode: auto-fit pill showing Scroll / Focus / Single -->
	<button
		class="ctl-item pill"
		type="button"
		onclick={() => (lyricMode = nextInCycle(LYRIC_MODES, lyricMode))}
		aria-label={`Mode: ${MODE_LABELS[lyricMode]}`}
	>
		<span class="pill-text-slot" use:smoothWidth={MODE_LABELS[lyricMode]}>
			<span class="pill-measure" aria-hidden="true">{MODE_LABELS[lyricMode]}</span>
			{#key lyricMode}
				<span
					class="pill-text"
					in:fly={{ y: calm() ? 0 : 7, duration: calm() ? 0 : 200, easing: cubicOut }}
					out:fly={{ y: calm() ? 0 : -7, duration: calm() ? 0 : 140, easing: cubicIn }}
				>{MODE_LABELS[lyricMode]}</span>
			{/key}
		</span>
		<span class="label">Mode</span>
	</button>

	<!-- Animation Preset: bounce / wave / slide / none -->
	<button
		class="ctl-item"
		class:on={lyricAnimation !== 'none'}
		type="button"
		onclick={() => (lyricAnimation = nextInCycle(LYRIC_ANIMATIONS, lyricAnimation))}
		aria-label={`Animation: ${ANIMATION_LABELS[lyricAnimation]}`}
		aria-pressed={lyricAnimation !== 'none'}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true">
			{#if lyricAnimation === 'bounce'}
				<path d="M3 17h14" class="dim" /><path d="M3 14C4 5 9 5 10 14C11 7 16 7 17 14" />
			{:else if lyricAnimation === 'wave'}
				<path d="M3 10C4.5 4 8.5 4 10 10S15.5 16 17 10" />
			{:else if lyricAnimation === 'slide'}
				<path d="M4 16.5h12" class="dim" /><path d="M10 13.5V4.5M6 8.5l4-4 4 4" />
			{:else}
				<circle cx="10" cy="10" r="7" class="dim" /><path d="M5 15 15 5" />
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
		<svg viewBox="0 0 20 20" aria-hidden="true">
			<g class:dim={hasSubs && romanizationMode === 'off'}><path d="M3 5h8M7 3v2M9.5 5C9 8.5 6.500 11 3 12.500M5 8c1 2 3 3.500 5 4.300" /><path d="M10.500 17 14 9l3.500 8M11.800 14h4.400" /></g>
			{#if hasSubs && romanizationMode === 'off'}
				<path d="M4 16 16 4" />
			{/if}
		</svg>
		<span class="label">Translation · {hasSubs ? romanizationMode : 'unavailable'}</span>
	</button>

	<!-- Font Family: auto-fit pill showing active font name -->
	<button
		class="ctl-item pill font-pill"
		type="button"
		onclick={() => (fontFamily = nextInCycle(LYRIC_FONTS, fontFamily))}
		aria-label={`Font: ${FONT_FAMILY_NAMES[fontFamily]}`}
	>
		<span
			class="pill-text-slot"
			style:font-family={FONT_FAMILY_CSS[fontFamily]}
			use:smoothWidth={FONT_FAMILY_NAMES[fontFamily]}
		>
			<span class="pill-measure" aria-hidden="true">{FONT_FAMILY_NAMES[fontFamily]}</span>
			{#key fontFamily}
				<span
					class="pill-text"
					in:fly={{ y: calm() ? 0 : 7, duration: calm() ? 0 : 200, easing: cubicOut }}
					out:fly={{ y: calm() ? 0 : -7, duration: calm() ? 0 : 140, easing: cubicIn }}
				>{FONT_FAMILY_NAMES[fontFamily]}</span>
			{/key}
		</span>
		<span class="label">Font</span>
	</button>

	<!-- Font Weight: stepped visual gauge -->
	<button
		class="ctl-item"
		type="button"
		onclick={() => (fontWeightPreset = nextInCycle(FONT_WEIGHT_PRESETS, fontWeightPreset))}
		aria-label={`Font weight: ${fontWeightPreset}`}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true">
			<g class={fontWeightPreset === 'thin' ? 'w1' : fontWeightPreset === 'regular' ? 'w2' : 'w3'}><path d="M3 15 7 5l4 10M4.4 11.5h5.2" /><circle cx="14.5" cy="12.5" r="2.5" /><path d="M17 10v5" /></g>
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
		class="ctl-item bg-ctl"
		class:on={backgroundPreset !== 'none'}
		type="button"
		onclick={() => (backgroundPreset = nextInCycle(BACKGROUND_PRESETS, backgroundPreset))}
		aria-pressed={backgroundPreset !== 'none'}
		aria-label={`Text background: ${BG_LABELS[backgroundPreset]}`}
	>
		<svg viewBox="0 0 20 20" aria-hidden="true">
			<rect x="3" y="3" width="14" height="14" rx="3" class:dim={backgroundPreset === 'none'} class:tint={backgroundPreset === 'half'} class:fill={backgroundPreset === 'solid'} />
			<path d="M7 8h6M7 12h4" class:knockout={backgroundPreset === 'solid'} />
		</svg>
		<span class="label">Background · {BG_LABELS[backgroundPreset]}</span>
	</button>

	{#if showClose && place !== 'right'}
		{@render closeButton()}
	{/if}
</div>

<!-- Feathered black circle backdrops: 6 small halos behind inactive (+) anchor
     buttons, plus 1 active halo positioned directly behind the actual lyrics. -->
<div
	class="anchor-backdrops"
	data-visible={open || forceVisible}
	aria-hidden="true"
>
	{#each ANCHOR_SPOTS as spot (spot.id)}
		{@const isActive = place === spot.place && vpos === spot.vpos}
		<span class={`anchor-halo spot-${spot.id}`} data-active={isActive}></span>
	{/each}
	{#if halo}
		<span
			class="lyric-halo"
			style:left={`${halo.x}px`}
			style:top={`${halo.y}px`}
			style:width={`${halo.size}px`}
			style:height={`${halo.size}px`}
		></span>
	{/if}
</div>

<!-- Full-screen 7-spot (+) anchor picker -->
<div
	class="anchor-overlay"
	data-visible={visible}
	data-vpos={vpos}
	role="group"
	aria-label="Lyrics anchor positions"
>
	{#if showQuitApp}
		<button
			class="quit-app-btn"
			class:at-top-left={place === 'right' && vpos === 'top'}
			type="button"
			disabled={!visible}
			tabindex={visible ? 0 : -1}
			aria-label="Close App"
			title="Close App"
			onclick={(e) => {
				e.stopPropagation();
				quitApp();
			}}
		>
			Close App
		</button>
	{/if}
	{#each ANCHOR_SPOTS as spot (spot.id)}
		{@const isActive = place === spot.place && vpos === spot.vpos}
		<button
			class={`anchor-btn spot-${spot.id}`}
			type="button"
			data-active={isActive}
			disabled={!visible || isActive}
			tabindex={visible && !isActive ? 0 : -1}
			aria-label={`Move lyrics to ${spot.label}`}
			title={spot.label}
			onclick={() => selectAnchor(spot.place, spot.vpos)}
		>
			<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M10 4.5v11M4.5 10h11" /></svg>
		</button>
	{/each}
</div>

<!-- lies over the lyric column; its edges are the drag handles -->
<div class="width-guide" data-visible={open || forceVisible} data-vpos={vpos} data-wide={width > 88} style:width={`${width}%`} role="group" aria-label="Lyrics width">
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
				<path class="scroll-arrow" d="M6 7l4-4 4 4" />
				<path class="scroll-arrow scroll-arrow-down" d="M6 13l4 4 4-4" />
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
	.ctl-item.pill {
		width: auto;
		min-width: calc(var(--dock-h) * 1.1);
		padding: 0 13px;
		border-radius: 999px;
		font-size: clamp(11px, 0.72vw, 13px);
		font-weight: 600;
		letter-spacing: -0.01em;
		line-height: 1;
	}
	.pill-text-slot {
		position: relative;
		display: inline-grid;
		place-items: center;
		height: 1.45em;
		overflow: hidden;
		pointer-events: none;
	}
	.pill-measure {
		grid-area: 1 / 1;
		visibility: hidden;
		white-space: nowrap;
		padding: 0 1px;
	}
	.pill-text {
		position: absolute;
		inset: 0;
		display: grid;
		place-items: center;
		white-space: nowrap;
	}
	/* one icon system: 20px grid, one size, one stroke, one faded tone */
	svg {
		display: block;
		width: clamp(15px, 1.02vw, 18px);
		height: clamp(15px, 1.02vw, 18px);
		overflow: visible;
		fill: none;
		stroke: currentColor;
		stroke-width: 1.6;
		stroke-linecap: round;
		stroke-linejoin: round;
		pointer-events: none;
	}
	svg .dim { opacity: 0.35; }
	svg .w1 { stroke-width: 1; }
	svg .w2 { stroke-width: 1.8; }
	svg .w3 { stroke-width: 2.8; }
	svg .tint { fill: currentColor; fill-opacity: 0.3; }
	svg .fill { fill: currentColor; }
	svg .knockout { stroke: #141414; }
	.bg-ctl svg { color: var(--ink); }
	.swatch {
		width: calc(100% - 12px);
		height: calc(100% - 12px);
		border-radius: 50%;
		background: var(--ink);
		pointer-events: none;
	}
	.swatch.dynamic {
		background: conic-gradient(from 45deg, #f472b6, #fbbf24, #34d399, #60a5fa, #a78bfa, #f472b6);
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
	/* beside the dashed line, not on it; tuck inside when width approaches 100% so it stays on screen */
	.font-rail.at-end { right: -36px; }
	.font-rail.at-start { left: -36px; }
	.width-guide[data-wide='true'] .font-rail.at-end { right: 14px; }
	.width-guide[data-wide='true'] .font-rail.at-start { left: 14px; }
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
	.width-guide[data-vpos='center'] .edge::before {
		mask-image: linear-gradient(to bottom, transparent, #000 22%, #000 78%, transparent);
	}
	.edge::after { top: calc(76% - 18px); width: 6px; height: 36px; background: rgba(235, 235, 235, 0.9); }
	.width-guide[data-vpos='top'] .edge::after { top: calc(24% - 18px); }
	.width-guide[data-vpos='center'] .edge::after { top: calc(50% - 18px); }
	.edge:focus-visible::after { outline: 2px solid #fff; outline-offset: 2px; }

	/* Feathered black circle backdrops: inactive halos sit behind each (+) button,
	   while `.lyric-halo` tracks the actual rendered lyric bounds. */
	.anchor-backdrops {
		position: fixed;
		inset: 0;
		z-index: -1;
		pointer-events: none;
		overflow: hidden;
		opacity: 0;
		transition: opacity 0.6s cubic-bezier(0.4, 0, 0.2, 1);
	}
	.anchor-backdrops[data-visible='true'] {
		opacity: 1;
	}
	.anchor-halo,
	.lyric-halo {
		position: absolute;
		translate: -50% -50%;
		background: radial-gradient(
			circle closest-side,
			rgba(0, 0, 0, 0.86) 0%,
			rgba(0, 0, 0, 0.64) 18%,
			rgba(0, 0, 0, 0.36) 36%,
			rgba(0, 0, 0, 0.16) 54%,
			rgba(0, 0, 0, 0.055) 72%,
			rgba(0, 0, 0, 0.012) 86%,
			transparent 100%
		);
	}
	.anchor-halo {
		width: max(108vw, 136vh);
		height: max(108vw, 136vh);
		transform: scale(0.22);
		opacity: 0.82;
	}
	.anchor-halo[data-active='true'] {
		transform: scale(0);
		opacity: 0;
	}
	.lyric-halo {
		opacity: 1;
	}
	.anchor-halo.spot-top-left { top: calc(21px + var(--dock-h) * 0.4025); left: calc(21px + var(--dock-h) * 0.4025); }
	.anchor-halo.spot-top-center { top: calc(21px + var(--dock-h) * 0.4025); left: 50%; }
	.anchor-halo.spot-top-right { top: calc(21px + var(--dock-h) * 0.4025); left: calc(100% - 21px - var(--dock-h) * 0.4025); }
	.anchor-halo.spot-middle-center { top: 50%; left: 50%; }
	.anchor-halo.spot-bottom-left { top: calc(100% - 21px - var(--dock-h) * 0.4025); left: calc(21px + var(--dock-h) * 0.4025); }
	.anchor-halo.spot-bottom-center { top: calc(100% - 21px - var(--dock-h) * 0.4025); left: 50%; }
	.anchor-halo.spot-bottom-right { top: calc(100% - 21px - var(--dock-h) * 0.4025); left: calc(100% - 21px - var(--dock-h) * 0.4025); }

	/* Full-screen 7-spot (+) anchor overlay */
	.anchor-overlay {
		position: fixed;
		inset: 0;
		z-index: 15;
		pointer-events: none;
		opacity: 0;
		transition: opacity 0.24s ease;
	}
	.anchor-overlay[data-visible='true'] {
		opacity: 1;
	}
	.anchor-btn {
		position: absolute;
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: calc(var(--dock-h) * 0.805);
		height: calc(var(--dock-h) * 0.805);
		padding: 0;
		border-radius: 50%;
		border: 0.75px solid color-mix(in srgb, var(--ink) 50%, transparent);
		background: color-mix(in srgb, var(--text-bg, #181818) 50%, transparent);
		color: var(--ink);
		opacity: 1;
		box-shadow: 0 0 24px 8px rgba(0, 0, 0, 0.5);
		cursor: pointer;
		pointer-events: none;
		-webkit-tap-highlight-color: transparent;
		transition:
			opacity 0.2s ease,
			transform 0.2s ease,
			background 0.18s ease,
			border-color 0.18s ease,
			color 0.18s ease;
	}
	.anchor-btn svg {
		width: clamp(11px, 0.72vw, 13px);
		height: clamp(11px, 0.72vw, 13px);
		stroke-width: 2.4;
		filter: drop-shadow(0 0 4px color-mix(in srgb, var(--ink) 35%, transparent));
	}
	.anchor-overlay[data-visible='true'] .anchor-btn:not([data-active='true']) {
		pointer-events: auto;
	}
	.anchor-btn[data-active='true'] {
		opacity: 0;
		transform: scale(0.75);
		pointer-events: none;
	}
	.anchor-btn:hover:not(:disabled),
	.anchor-btn:focus-visible:not(:disabled) {
		background: color-mix(in srgb, var(--text-bg, #282828) 92%, var(--ink) 8%);
		border-color: var(--ink);
		color: var(--ink);
		transform: scale(1.1);
	}
	.anchor-btn:active:not(:disabled) {
		transform: scale(0.94);
	}
	.anchor-btn:focus-visible {
		outline: 2px solid color-mix(in srgb, var(--ink) 80%, transparent);
		outline-offset: 2px;
	}
	.anchor-btn.spot-top-left { top: 21px; left: 21px; }
	.anchor-btn.spot-top-center { top: 21px; left: 50%; translate: -50% 0; }
	.anchor-btn.spot-top-right { top: 21px; right: 21px; }
	.anchor-btn.spot-middle-center { top: 50%; left: 50%; translate: -50% -50%; }
	.anchor-btn.spot-bottom-left { bottom: 21px; left: 21px; }
	.anchor-btn.spot-bottom-center { bottom: 21px; left: 50%; translate: -50% 0; }
	.anchor-btn.spot-bottom-right { bottom: 21px; right: 21px; }

	/* Semi-transparent red "Close App" pill beside the top-right (+) position icon */
	.quit-app-btn {
		position: absolute;
		top: 21px;
		right: calc(21px + var(--dock-h) * 0.805 + 10px);
		display: inline-flex;
		align-items: center;
		justify-content: center;
		height: calc(var(--dock-h) * 0.805);
		padding: 0 12px;
		border-radius: 999px;
		border: 0.75px solid rgba(220, 68, 68, 0.55);
		background: rgba(145, 22, 22, 0.56);
		color: rgba(255, 255, 255, 0.94);
		font: inherit;
		font-size: clamp(10px, 0.68vw, 12px);
		font-weight: 600;
		letter-spacing: -0.01em;
		line-height: 1;
		white-space: nowrap;
		box-shadow: 0 0 20px 6px rgba(0, 0, 0, 0.45);
		cursor: pointer;
		pointer-events: none;
		-webkit-tap-highlight-color: transparent;
		transition:
			opacity 0.2s ease,
			transform 0.18s ease,
			background 0.18s ease,
			border-color 0.18s ease,
			color 0.18s ease;
	}
	.quit-app-btn.at-top-left {
		right: auto;
		left: calc(21px + var(--dock-h) * 0.805 + 10px);
	}
	.anchor-overlay[data-visible='true'] .quit-app-btn {
		pointer-events: auto;
	}
	.quit-app-btn:hover:not(:disabled),
	.quit-app-btn:focus-visible:not(:disabled) {
		background: rgba(180, 26, 26, 0.82);
		border-color: rgba(245, 96, 96, 0.88);
		color: #fff;
		transform: scale(1.04);
	}
	.quit-app-btn:active:not(:disabled) {
		transform: scale(0.95);
	}
	.quit-app-btn:focus-visible {
		outline: 2px solid rgba(235, 84, 84, 0.85);
		outline-offset: 2px;
	}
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
		.lyric-control-close,
		.anchor-backdrops,
		.anchor-halo,
		.lyric-halo,
		.anchor-overlay,
		.anchor-btn,
		.quit-app-btn {
			transition: none;
		}
		.scroll-arrow { animation: none; }
	}
</style>
