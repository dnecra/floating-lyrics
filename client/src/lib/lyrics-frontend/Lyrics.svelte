<script lang="ts">
	import { animate, motionValue, type AnimationPlaybackControls, type MotionValue } from 'motion';
	import { onMount, untrack } from 'svelte';
	import type { LyricMode, LyricAnimation, Line, Place, TimedWord } from './types';
	import { isNote, words } from './words';
	import { ahead, countdownDots, COUNTDOWN_MIN_BLANK_MS, BROWSE_REST_MS, REPLAY_MS } from './timing';
	import { waveReach, waveScale } from './wave-plan';
	import CountdownDots from './CountdownDots.svelte';

	type Props = {
		lines: Line[];
		active: number;
		playing?: boolean;
		showRoma: boolean;
		showTr: boolean;
		zoom: number;
		place: Place;
		width: number; // percent of the stage
		/** Playback position in seconds, for word-synced highlighting. */
		elapsed?: number;
		/** Lines before this index are faded out (blank-line cutoff). */
		cutoff?: number;
		karaoke?: boolean;
		lyricAnimation?: LyricAnimation;
		lyricMode?: LyricMode;
		/** Wait until the song metadata has completed its entrance before drawing lyrics. */
		songInfoReady?: boolean;
		/**
		 * Wait until the playback position can be trusted before drawing. Right after a song change
		 * the first position can be a stale replay; drawing at it and then correcting would scroll
		 * across the whole song in front of the person.
		 */
		positionReady?: boolean;
	};
	let { lines, active, playing = false, showRoma, showTr, zoom, place, width, elapsed = 0, cutoff = -1, karaoke = true, lyricAnimation = 'bounce', lyricMode = 'scroll', songInfoReady = true, positionReady = true }: Props = $props();

	// Nothing is drawn, or even laid out, until the page says the first draw can be the real one.
	const open = $derived(songInfoReady && positionReady);

	const elapsedMs = $derived(elapsed * 1000);

	// ── How the motion works ────────────────────────────────────────────────
	// The browser lays the lines out in normal flow, so they can never overlap.
	// Every line sits at the same scroll offset `S`, written as a `translateY`.
	// Three kinds of movement get there:
	//
	// • stepping to the next line → each line springs to the new `S`, lines below
	//   start a beat later (the ripple). Only used for a step of one or two lines.
	// • everything else (seeking, browsing, letting go after browsing) → all lines
	//   snap to the new `S` at once and the whole `.lyric-region` is displaced back by the
	//   same amount, then one spring brings that displacement to 0. Since the lines
	//   never move relative to each other there is nothing to tear apart, however
	//   far or however often the target jumps. A new jump continues from where the
	//   block visibly is, and keeps its velocity.
	// • anything that changes the layout (zoom, romaji, window size, font load)
	//   → lines snap to the new offset in the same frame, so nothing ever chases
	//   a moving layout. Zoom is smoothed by scaling the whole block instead.
	// All springs use bounce 0 (critically damped): they cannot overshoot.
	//
	// The block rests on the bottom edge of the stage. Three lines show, the active one in the
	// middle, inside a feathered mask (--feather-* below); the rest are faded out. Browsing slides
	// lines through the mask.

	const SPRING = {
		follow: { type: 'spring', visualDuration: 0.55, bounce: 0 },
		browse: { type: 'spring', visualDuration: 0.3, bounce: 0 },
		seek: { type: 'spring', visualDuration: 0.65, bounce: 0 }
	} as const;
	const RIPPLE = 0.045; // seconds between neighbouring lines
	const RIPPLE_ROWS = 8; // the ripple stops growing after this many lines
	const ENTER = 56; // px the lines rise from on first show
	const ENTER_DELAY = 0; // song-info readiness is coordinated by the page before lyrics mount visually
	const ENTER_EASE = [0.22, 1, 0.36, 1] as const; // smooth, gentle landing
	const ENTER_TIME = 1.8; // seconds
	const ENTER_STAGGER = 0.09; // seconds between lines
	const STEP_MAX = 2; // forward steps up to this many lines still get the ripple
	const SPAN = 4; // lines this close to the active one get their own spring and layer
	const TRAVELLED = 32; // px left of a jump when far lines hide again

	const SINGLE_REACH = 60; // px: the longest slide in single mode
	const QUIET = 500; // ms without animation after the tab is shown again

	// word stagger: 55ms apart, squeezed on long lines so the last word never lags
	const delay = (i: number, count: number, start = 80) => Math.round(start + i * Math.min(55, 600 / count));
	// Word-synced chunks → display tokens: words keep their chunk timestamp,
	// whitespace is rendered untouched so the text stays identical.
	function timedTokens(chunks: TimedWord[]): { text: string; word: boolean; t: number }[] {
		const tokens: { text: string; word: boolean; t: number }[] = [];
		for (const chunk of chunks) {
			for (const part of chunk.text.match(/\s+|[^\s]+/g) ?? []) {
				tokens.push({ text: part, word: !/^\s+$/.test(part), t: chunk.t });
			}
		}
		return tokens;
	}
	// Scripts written without spaces have no word to keep whole: they may wrap.
	const LOOSE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}]/u;
	type Part = { text: string; t: number; k: number };
	// Timed chunks with no space between them (syllables) are one word.
	function joinWords(tokens: { text: string; word: boolean; t: number }[]): (Part[] | string)[] {
		const out: (Part[] | string)[] = [];
		tokens.forEach(({ text, word, t }, k) => {
			const last = out.at(-1);
			if (!word) out.push(text);
			else if (Array.isArray(last) && !LOOSE.test(text)) last.push({ text, t, k });
			else out.push([{ text, t, k }]);
		});
		return out;
	}
	// each row starts its own wave after the one above it
	const ROW = 240;
	// one query object for the lifetime of the page; `.matches` always reads the live value
	let reducedMotion: MediaQueryList | undefined;
	const calm = () => (reducedMotion ??= matchMedia('(prefers-reduced-motion: reduce)')).matches;
	let devFancyDisabled = $state(false);
	const fancyOff = () => devFancyDisabled;
	const visuallyHidden = () => document.hidden || document.body.classList.contains('lyrics-window-hidden');

	// One spring value per line is the only thing that ever writes its position.
	type Row = {
		y: MotionValue<number>;
		start: number; // when its move begins (after its ripple delay)
	};

	let stage: HTMLElement;
	let modeFadeTimer: ReturnType<typeof setTimeout> | undefined;
	$effect(() => {
		lyricMode;
		if (!stage) return;
		stage.classList.add('mode-changing');
		clearTimeout(modeFadeTimer);
		modeFadeTimer = setTimeout(() => stage.classList.remove('mode-changing'), 280);
		return () => clearTimeout(modeFadeTimer);
	});
	let region: HTMLElement; // .lyric-region: the lines themselves
	let ready = $state(false); // wait for the font, so the first layout is the real one
	let layoutTick = $state(0); // bumped whenever the stage or a line changes size
	let settled = $state(false);
	let positioned = $state(false); // reveal only after the first layout has been applied
	let manual = $state<number | null>(null);
	let timer: ReturnType<typeof setTimeout> | undefined;
	let scrollFrame = 0;
	let pendingScroll = 0;
	let enterTimer: ReturnType<typeof setTimeout> | undefined;
	const current = $derived(active); // only changes when the line number does

	// Karaoke lights only what has been sung. Lines scroll in early (SCROLL_LEAD_MS), so the
	// line being sung can still be the one before the active line.
	const synced = $derived(karaoke && lines.some((line) => line.words?.length));
	const voice = $derived(elapsedMs < (lines[current]?.t ?? 0) ? current - 1 : current);

	// Scroll mode: during a blank line the next line stays hidden until the countdown starts.
	const holding = $derived(
		lyricMode === 'scroll' &&
			!!lines[current]?.blank &&
			!!lines[current + 1] &&
			countdownDots(lines[current + 1].t, elapsedMs) === 0
	);

	// the line that was active just before, so its glow can finish instead of being cut
	let before = $state(-1);
	let trail = untrack(() => active);
	$effect.pre(() => {
		if (active === trail) return;
		before = trail;
		trail = active;
	});

	// Row identity is stable for a lyrics payload. Refresh only after the keyed DOM changes.
	let rowCache: HTMLElement[] = [];
	const rows = () => rowCache.length ? rowCache : (rowCache = [...region.querySelectorAll<HTMLElement>('.line')]);
	type Metrics = { tops: number[]; heights: number[]; view: number; stageTop: number; tailFont: number; lastMargin: number };
	let metrics: Metrics | undefined;
	let metricsDirty = true;
	let fitDirty = true;
	function invalidateLayout(refit = true) {
		metricsDirty = true;
		if (refit) fitDirty = true;
	}
	function measure(els: HTMLElement[]): Metrics {
		if (!metricsDirty && metrics && metrics.tops.length === els.length) return metrics;
		const tops = els.map(el => el.offsetTop);
		const heights = els.map(el => el.offsetHeight);
		const first = getComputedStyle(els[0]);
		metrics = { tops, heights, view: stage.clientHeight, stageTop: stage.offsetTop,
			tailFont: parseFloat(first.fontSize) || 32,
			lastMargin: parseFloat(getComputedStyle(els[els.length - 1]).marginBottom) || 0 };
		metricsDirty = false;
		return metrics;
	}

	let wasHidden = false;
	function syncVisibility() {
		const hidden = visuallyHidden();
		if (hidden === wasHidden) return;
		wasHidden = hidden;
		visibility();
		if (!hidden) {
			invalidateLayout();
			layoutTick++;
		}
	}

	onMount(() => {
		let alive = true;
		const root = document.documentElement;
		devFancyDisabled = root.classList.contains('dev-no-fancy');
		const classObserver = new MutationObserver(() => {
			devFancyDisabled = root.classList.contains('dev-no-fancy');
		});
		classObserver.observe(root, { attributes: true, attributeFilter: ['class'] });
		wasHidden = visuallyHidden();
		const bodyObserver = new MutationObserver(syncVisibility);
		bodyObserver.observe(document.body, { attributes: true, attributeFilter: ['class'] });
		void stage.offsetHeight; // lay out once so the font starts loading
		let waitTimer: ReturnType<typeof setTimeout> | undefined;
		const wait = new Promise((done) => (waitTimer = setTimeout(done, 1200)));
		Promise.race([document.fonts.ready, wait]).then(() => requestAnimationFrame(() => alive && (ready = true)));
		return () => { alive = false; clearTimeout(waitTimer); classObserver.disconnect(); bodyObserver.disconnect(); };
	});

	// tell the mover whenever the stage or any line changes size
	$effect(() => {
		void lines;
		rowCache = [];
		invalidateLayout();
		const observer = new ResizeObserver(() => { invalidateLayout(); layoutTick++; });
		observer.observe(stage);
		rows().forEach((el) => observer.observe(el));
		return () => observer.disconnect();
	});

	// ── the mover ───────────────────────────────────────────────────────────
	// keyed by element, so a re-created line never inherits an old line's state
	const runs = new WeakMap<HTMLElement, Row>();
	let entered = false;
	let lastIndex = untrack(() => active);
	let lastS = 0;
	let lastView = 0;
	let lastTops: number[] = [];
	let lastBrowsing = false;
	let lastPlace = untrack(() => place);
	let drawnAt = 0;
	let lastMode = untrack(() => lyricMode);

	// Resuming after a pause: the clock may have been corrected while the page
	// sat still, so place the lyrics at once instead of playing the catch-up
	// scroll - that catch-up reads as the animation restarting with a jiggle.
	let lastPlaying = untrack(() => playing);
	$effect(() => {
		const now = playing;
		if (now === lastPlaying) return;
		lastPlaying = now;
		if (!now) return;
		quietUntil = performance.now() + QUIET;
		layoutTick++;
	});

	// How far the whole block is still displaced from its resting place (px), and how
	// visible it is. Both are written straight to the region, never through the lines.
	const drift = motionValue(0);
	const fade = motionValue(1);
	let driftRun: AnimationPlaybackControls | undefined;
	let fadeRun: AnimationPlaybackControls | undefined;

	// When playback reaches an empty/end state, fade the lyric group away instead
	// of letting the final frame disappear abruptly. A new lyric payload restores it.
	$effect(() => {
		const hasLyrics = lines.length > 0;
		if (calm()) {
			fadeRun?.stop();
			fade.set(hasLyrics ? 1 : 0);
			return;
		}
		fadeRun?.stop();
		fadeRun = animate(fade, hasLyrics ? 1 : 0, {
			duration: 0.48,
			ease: 'easeInOut'
		});
	});

	onMount(() => {
		const stopDrift = drift.on('change', (v) => {
			region.style.translate = v ? `0 ${v}px` : '';
			if (Math.abs(v) < TRAVELLED) region.classList.remove('travelling');
		});
		const stopFade = fade.on('change', (v) => (region.style.opacity = v >= 1 ? '' : String(v)));
		return () => {
			stopDrift();
			stopFade();
			driftRun?.stop();
			fadeRun?.stop();
		};
	});

	const same = (a: number[], b: number[]) => a.length === b.length && a.every((v, i) => Math.abs(v - b[i]) < 0.5);
	
	// Where the lines belong for this moment. `S` is the offset every line is moved by.
	// Left and right rest on the bottom edge: the line after the active one sits at the bottom
	// of the page. The middle position centres the active line on the screen instead. The bottom
	// slot is reserved even after the last line, so the active line stays in the middle.
	// Browsing can bring any line into that middle slot.
	function layout(els: HTMLElement[], index: number, view: number, browsing: number | null, hold = false) {
		const at = (i: number) => els[Math.min(Math.max(i, 0), els.length - 1)];
		const m = measure(els);
		const idx = (i: number) => Math.min(Math.max(i, 0), els.length - 1);
		const bottom = (i: number) => m.tops[idx(i)] + m.heights[idx(i)];
		const middle = (i: number) => m.tops[idx(i)] + m.heights[idx(i)] / 2;
		// the bottom of the group when line `i` is in the middle of the three
		const slot = (i: number) => {
			const next = i + 1 < els.length ? at(i + 1) : null;
			if (next) return bottom(i + 1);
			return bottom(i) + m.lastMargin;
		};
		// room under the group, so descenders and the feather never reach the edge of the box
		// Single mode rests the active line itself on the bottom edge, in every position.
		const single = lyricMode === 'single';
		const tail = m.tailFont * (single ? 0.25 : 0.6);
		// before the first line, the first line waits at the focus
		const focus = Math.max(index, 0);
		const anchor = (single || hold ? bottom(focus) : slot(focus)) + tail;
		let follow = view - anchor;
		let ceil = view - tail - slot(0);
		let floor = view - tail - slot(els.length - 1);
		if (place === 'middle' && !single) {
			// centred on the screen
			const centre = window.innerHeight / 2 - m.stageTop;
			follow = centre - middle(focus);
			ceil = centre - middle(0);
			floor = centre - middle(els.length - 1);
		}
		const S = browsing === null ? follow : Math.min(ceil, Math.max(floor, browsing));
		return { S, anchor, follow, floor, ceil, tail };
	}

	// The mask: solid over the active line, softening across the previous and next
	// lines, and clear only beyond them. Measured from the resting layout, so browsing does not move it.
	function feather(tops: number[], heights: number[], index: number, follow: number, anchor: number, tail: number, hold: boolean) {
		const i = Math.min(Math.max(index, 0), tops.length - 1);
		const top = tops[i] + follow;
		// a held blank has nothing under it: keep the mask solid there, so its rise is not cut
		const end = top + heights[i] + (hold ? tail : 0);
		const above = i > 0 ? tops[i] - tops[i - 1] : heights[i];
		const last = Math.max(anchor - tail + follow, end);
		stage.style.setProperty('--feather-tail', `${tail}px`);
		stage.style.setProperty('--feather-a', `${top - above - tail}px`);
		stage.style.setProperty('--feather-b', `${top}px`);
		stage.style.setProperty('--feather-c', `${end}px`);
		stage.style.setProperty('--feather-d', `${last + tail}px`);
	}

	// Words never break. If one is wider than the column, the text is set smaller until it fits.
	// The factor is ONE value for the whole block (a custom property on .lyric-region that every row
	// inherits), taken from the tightest row. Fitting each row on its own left some lines shrunk and
	// others at full size whenever the window got narrower (devtools opening, say).
	const FIT_MIN = 0.25;
	function fit(els: HTMLElement[]) {
		const now = Number(region.style.getPropertyValue('--fit')) || 1;
		let next = 1;
		for (const row of els.flatMap((el) => [...el.querySelectorAll<HTMLElement>(':scope > p')])) {
			let widest = 0;
			for (const word of row.querySelectorAll<HTMLElement>(':scope > .joined, :scope > .word:not(.loose)')) {
				widest = Math.max(widest, word.offsetWidth);
			}
			// `widest` was measured at `now`, so this is the factor that would make it fit exactly
			if (widest) next = Math.min(next, (now * (row.clientWidth - 1)) / widest);
		}
		next = Math.max(FIT_MIN, next);
		if (Math.abs(next - now) > 0.01) region.style.setProperty('--fit', String(next));
	}

	function rowOf(el: HTMLElement): Row {
		let row = runs.get(el);
		if (!row) {
			const y = motionValue(lastS);
			y.on('change', (v) => (el.style.transform = `translateY(${v}px)`));
			el.style.transform = `translateY(${lastS}px)`;
			runs.set(el, (row = { y, start: 0 }));
		}
		return row;
	}

	// retargeting a running value keeps its velocity
	function glide(row: Row, S: number, spring: object, wait = 0) {
		row.start = performance.now() + wait * 1000;
		animate(row.y, S, { ...spring, delay: wait });
	}

	// Displace the whole block by `from` px and let one spring bring it home. The spring
	// carries on with the speed the block already had, so back-to-back jumps stay fluid.
	function carry(from: number, spring: object, push: number) {
		const speed = drift.getVelocity() + push;
		driftRun?.stop();
		// while the block travels, the lines it passes are shown (the mask still frames them)
		region.classList.toggle('travelling', lyricMode !== 'single' && Math.abs(from) > TRAVELLED);
		drift.set(from);
		driftRun = animate(drift, 0, { ...spring, velocity: speed });
	}

	function run(index: number, browsing: number | null) {
		const els = rows();
		const view = stage.clientHeight;
		if (!els.length || !view || visuallyHidden()) return;

		if (fitDirty) {
			fitDirty = false;
			fit(els);
		}
		const { S, anchor, follow, tail } = layout(els, index, view, browsing, holding && browsing === null);
		const focus = Math.max(index, 0);
		const shown = (i: number) => {
			const around = lyricMode === 'single' ? 0 : 1; // lines shown each side of the active one
			return Math.abs(i - focus) <= around;
		};
		// read everything first, then write, so the browser lays out once
		const { tops, heights, stageTop } = measure(els);

		// for zoom to scale around: the screen's centre, or the bottom of the kept lines
		drawnAt = place === 'middle' && lyricMode !== 'single' ? window.innerHeight / 2 - stageTop : anchor - tail + follow;
		const hold = holding && browsing === null;
		feather(tops, heights, index, follow, anchor, tail, hold);
		const relaid = !same(tops, lastTops) || view !== lastView || place !== lastPlace || lyricMode !== lastMode;
		let regionTop = Infinity;
		let regionBottom = -Infinity;
		const moved = S !== lastS;
		const forward = index - lastIndex;
		// Still arriving: the lines are mid-fade from their first draw. A big move now is a correction
		// of where they belong (the clock was fixed up), not somebody seeking, so there is nothing
		// to scroll through: put them where they belong and bring them in again from there.
		const inEntrance = region.classList.contains('entering');
		const mode = !entered
			? 'enter'
			: relaid
				? 'snap'
				: !moved
					? 'none'
					: browsing !== null
						? 'browse'
						: lastBrowsing
							? 'release' // back to following after browsing
							: forward >= 0 && forward <= STEP_MAX && Math.abs(S - lastS) < view * 0.9
								? 'step'
								: inEntrance
									? 'reenter'
									: 'seek'
		const still = calm() || fancyOff() || visuallyHidden() || performance.now() < quietUntil;
		const now = performance.now();
		const jump = !still && (mode === 'browse' || mode === 'release' || mode === 'seek');

		// ── a jump: place every line at the new offset, and let the block catch up ──
		let from = drift.get();
		let push = 0; // speed the lead line already had
		const gaps = new Map<number, number>(); // lines still mid-glide: how far they are from the lead line
		if (jump) {
			const lead = els[lastIndex] && rowOf(els[lastIndex]);
			const leadY = lead ? lead.y.get() : lastS;
			push = lead?.y.getVelocity() ?? 0;
			els.forEach((el, i) => {
				const { y } = rowOf(el);
				if (y.isAnimating() && i !== lastIndex) gaps.set(i, y.get() - leadY);
			});
			from = leadY + drift.get() - S;
			if (lyricMode === 'single') from = Math.max(-SINGLE_REACH, Math.min(SINGLE_REACH, from));
		}

		// on first show the lines arrive one after another, from the previous line down
		const entering = (i: number) => ENTER_DELAY + ENTER_STAGGER * Math.min(Math.max(i - focus + 1, 0), 3);
		const entrance = mode === 'enter' || mode === 'reenter';
		if (entrance && !still) {
			region.classList.add('entering');
			// a held blank rises from below the stage's edge and is the only line showing: unclip it meanwhile
			region.classList.toggle('solo', hold);
			clearTimeout(enterTimer);
			enterTimer = setTimeout(() => region.classList.remove('entering', 'solo'), (ENTER_DELAY + ENTER_STAGGER * 3 + ENTER_TIME) * 1000);
		}

		// every line is drawn and placed on every move, so none can be left at a stale offset
		for (let i = 0; i < els.length; i++) {
			const el = els[i];
			const row = rowOf(el);
			const h = heights[i];
			// after a re-entrance the old position is gone: its lines are not worth a layer
			const near = Math.abs(i - focus) <= SPAN || (mode !== 'reenter' && Math.abs(i - lastIndex) <= SPAN);
			el.classList.toggle('near', near);

			// position
			if (mode === 'none') {
				// nothing moved
			} else if (still || mode === 'snap' || !near) {
				row.y.jump(S); // far lines are invisible: no spring needed
			} else if (jump) {
				// lines move together; one that was mid-glide keeps its gap, then settles
				const gap = gaps.get(i) ?? 0;
				row.y.jump(S + gap);
				if (Math.abs(gap) > 0.5) glide(row, S, SPRING.browse);
			} else if (entrance) {
				row.y.jump(S + ENTER);
				glide(row, S, { duration: ENTER_TIME, ease: ENTER_EASE }, entering(i));
			} else {
				// the ripple: a line already moving just retargets, so it never stops and waits again
				const moving = row.y.isAnimating() && now >= row.start;
				const wait = mode === 'step' && !moving ? RIPPLE * Math.min(Math.max(i - index, 0), RIPPLE_ROWS) : 0;
				glide(row, S, SPRING.follow, wait);
			}

			// look: app.css does the fading
			// a line that would hang over the edge of the box fades out whole, so none is ever cut
			const whole = tops[i] + S >= -4 && tops[i] + h + S <= view + 4;
			if (shown(i)) {
				const rest = tops[i] + follow;
				regionTop = Math.min(regionTop, rest);
				regionBottom = Math.max(regionBottom, rest + h);
			}
			if (entrance) el.style.setProperty('--enter-delay', `${entering(i)}s`);
			// the held line keeps its place in the layout; it is only not painted
			const held = holding && browsing === null && i === index + 1;
			// middle keeps the blank centred, so the block stays put at the countdown: scroll the new line in by itself
			const arriving = !held && el.classList.contains('held') && mode === 'none' && !still;
			el.classList.toggle('held', held);
			if (arriving) {
				row.y.jump(S + h);
				glide(row, S, SPRING.follow);
			}
			el.dataset.look = browsing !== null ? 'browsing' : i === index ? 'active' : shown(i) && whole && !held ? 'near' : 'far';
		}

		// where the lyrics rest, in the stage's coordinates: LyricControl uses it as the hover area
		region.dataset.top = String(Math.max(0, regionTop));
		region.dataset.bottom = String(Math.min(view, regionBottom));

		if (jump) {
			carry(from, mode === 'browse' ? SPRING.browse : mode === 'release' ? SPRING.follow : SPRING.seek, push);
		}

		entered = true;
		positioned = true;
		// the first mask is placed without a transition; later ones glide with the lines
		if (!settled) requestAnimationFrame(() => (settled = true));
		// a re-entrance moves the lines at once, so the mask must not glide there behind them
		if (mode === 'reenter') {
			stage.style.transition = 'none';
			// two frames: the style has to be recalculated once with the new mask before the glide is allowed back
			requestAnimationFrame(() => requestAnimationFrame(() => stage.style.removeProperty('transition')));
		}
		lastIndex = index;
		lastS = S;
		lastView = view;
		lastTops = tops;
		lastBrowsing = browsing !== null;
		lastPlace = place;
		lastMode = lyricMode;
	}

	$effect(() => {
		void zoom; void showRoma; void showTr; void width; void lyricMode; void place;
		invalidateLayout();
	});

	$effect(() => {
		// everything that can change where lines should be
		void lines;
		void layoutTick;
		void fancyOff();
		void zoom;
		void showRoma;
		void showTr;
		void place;
		void lyricMode;
		void holding;
		const index = active;
		const browsing = manual;
		if (!ready || !open) return;
		untrack(() => run(index, browsing));
	});

	// Zoom changes the layout at once; scale the whole block from its old size so
	// the change reads as one smooth motion instead of every line jumping. Each
	// new change continues from the current visual scale AND its current speed, so
	// neither a fast wheel run nor a width drag (which changes the size every frame)
	// restarts the motion from standstill: the text glides instead of stuttering.
	//
	// The scale chases 1 with a critically damped spring (no overshoot), integrated here
	// with its exact solution, so its speed is tracked by us and is only ever carried over.
	// (A Motion value's own velocity also counts the jump we make to keep the visible size, and feeds back.)
	const ZOOM_OMEGA = (2 * Math.PI) / 0.4; // settles in about 0.4 s, like the springs above
	let zoomX = 0; // scale - 1
	let zoomV = 0; // its speed, per second
	let zoomFrame = 0;
	let zoomAt = 0;
	function zoomStep(now: number) {
		const dt = Math.min(0.05, Math.max(0, (now - zoomAt) / 1000));
		zoomAt = now;
		const e = Math.exp(-ZOOM_OMEGA * dt);
		const c = zoomV + ZOOM_OMEGA * zoomX;
		zoomX = (zoomX + c * dt) * e;
		zoomV = (zoomV - ZOOM_OMEGA * c * dt) * e;
		if (Math.abs(zoomX) < 1e-4 && Math.abs(zoomV) < 1e-3) {
			zoomX = zoomV = zoomFrame = 0;
			region.style.scale = '';
			return;
		}
		// set directly: a CSS variable here would re-style every line on every step
		region.style.scale = String(1 + zoomX);
		zoomFrame = requestAnimationFrame(zoomStep);
	}
	onMount(() => () => cancelAnimationFrame(zoomFrame));

	let lastZoom = untrack(() => zoom);
	$effect(() => {
		const next = zoom;
		const ratio = lastZoom / next;
		lastZoom = next;
		if (ratio === 1 || !ready || calm() || fancyOff()) return;
		region.style.transformOrigin = `${place === 'left' ? 'left' : place === 'right' ? 'right' : 'center'} ${drawnAt}px`;
		// the layout is already at its new size: scale the block back so it looks the same as a moment ago
		const scale = (1 + zoomX) * ratio;
		zoomX = scale - 1;
		zoomV *= ratio;
		region.style.scale = String(scale);
		if (!zoomFrame) {
			zoomAt = performance.now();
			zoomFrame = requestAnimationFrame(zoomStep);
		}
	});

	// ── words ───────────────────────────────────────────────────────────────
	// Word bounce and glow, started each time a line becomes active. A wave is fitted to the time
	// its line has before the next one takes over (wave-plan.ts): squeezed when that is short,
	// skipped when there is no room for it to read, so it never has to be cut off half way.
	// Whatever is still moving when the next line takes over (a seek, say) is eased back to rest
	// rather than sped up or snapped, which would show as a jiggle.
	type Wave = { go: AnimationPlaybackControls; at: number; el: HTMLElement; glow: boolean }; // `at`: when it starts, in ms
	const waves = new Map<HTMLElement, Wave[]>();
	const settling = new Set<Animation>();
	const SETTLE = 0.18; // seconds a leftover wave takes to come to rest

	function settle(row: HTMLElement) {
		const list = waves.get(row);
		// Cancel only settling animations belonging to this row, not unrelated effects.
		for (const animation of settling) {
			const target = (animation.effect as KeyframeEffect | null)?.target;
			if (target instanceof Element && row.contains(target)) animation.cancel();
		}
		if (!list) return;
		waves.delete(row);
		const now = performance.now();
		// read every pose first, then write, so the page is styled once
		const poses = list.map(({ el, glow, at }) => (now < at ? null : getComputedStyle(el)[glow ? 'opacity' : 'transform']));
		list.forEach(({ go, el, glow }, n) => {
			go.cancel();
			const from = poses[n];
			if (from === null) return; // not started yet: still at rest, nothing to undo
			const to = glow ? { opacity: '0' } : { transform: 'translateY(0px)' };
			if (glow ? Number(from) < 0.01 : from === 'none') return;
			// plain WAAPI: it blends a mid-wave matrix into rest, and leaves no inline style behind
			const animation = el.animate([glow ? { opacity: from } : { transform: from }, to], { duration: SETTLE * 1000, easing: 'ease-out' });
			settling.add(animation);
			void animation.finished.catch(() => {}).finally(() => settling.delete(animation));
		});
	}

	// every style starts and ends at rest. `k` (0..1) shrinks how far a squeezed wave reaches.
	const rise = (em: number) => (k: number) => ['translateY(0em)', `translateY(${-em * k}em)`, 'translateY(0em)'];
	const WAVES = {
		bounce: { frames: rise(0.4), duration: 1.2, times: [0, 0.35, 1], ease: [[0.3, 0.5, 0.3, 1], [0.4, 0, 0.15, 1]] as [number, number, number, number][] }
	};
	// When the clock is corrected the active line can step back a line and forward again. That is
	// the same line coming back, not a new one: it must not bounce a second time.
	const played = new WeakMap<HTMLElement, { at: number; kind: LyricAnimation }>();
	$effect(() => {
		void fancyOff();
		if (fancyOff() || lyricAnimation !== 'bounce') {
			[...waves.keys()].forEach(settle);
			return;
		}
		const { frames, duration, times, ease } = WAVES.bounce;
		const row = rows()[current];
		if (!row || calm() || visuallyHidden()) return;
		[...waves.keys()].forEach(settle); // the previous line's, and this one's if it is activated again within its own wave
		const again = played.get(row);
		if (again && again.kind === lyricAnimation && performance.now() - again.at < REPLAY_MS) return;

		const els = [...row.querySelectorAll<HTMLElement>('.word:not(.note)')];
		if (!els.length) return;
		// how long the wave needs at normal speed, against what the line has left before the next takes over
		const last = Math.max(...els.map((word) => Number(word.dataset.delay)));
		const full = last + duration * 1000;
		const room = untrack(() => {
			const next = lines[current + 1];
			// paused or on the last line, the line stays up as long as it takes
			return playing && next ? next.t - ahead(elapsedMs) : Infinity;
		});
		const scale = waveScale(full, room);
		if (!scale) return;
		const pose = frames(waveReach(scale));

		const start = performance.now();
		played.set(row, { at: start, kind: lyricAnimation });
		const running = els.flatMap((word) => {
			const delay = (Number(word.dataset.delay) / 1000) * scale;
			const glow = word.querySelector<HTMLElement>('.glow');
			const at = start + delay * 1000;
			// a transform string (not `y`) keeps this independent of anything else moving the word
			const bounce = animate(word, { transform: pose }, { duration: duration * scale, delay, times, ease });
			if (!glow) return [{ go: bounce, at, el: word, glow: false }];
			return [
				{ go: bounce, at, el: word, glow: false },
				{ go: animate(glow, { opacity: [0, 1, 0] }, { duration: duration * scale, delay, times, ease }), at, el: glow, glow: true }
			];
		});
		waves.set(row, running);
	});
	$effect(() => () => { waves.forEach((list) => list.forEach(({ go }) => go.cancel())); settling.forEach(a => a.cancel()); });

	// romaji and translation rows grow and shrink in place instead of popping in
	// (`transition:` always reports "both", so this is wired up as separate in: and out:)
	function reveal(node: HTMLElement, { open }: { open: boolean }) {
		// rows far off screen just appear or vanish: nobody sees them move
		if (calm() || fancyOff() || !node.closest('.line.near')) return { duration: 0 };
		const height = node.offsetHeight;
		const gap = parseFloat(getComputedStyle(node).marginTop) || 0;
		// write after every row has been measured, so the page is laid out once, not once per row
		queueMicrotask(() => {
			if (open) Object.assign(node.style, { height: '0px', marginTop: '0px', opacity: '0' });
			if (!node.isConnected) return;
			const go = animate(
				node,
				open
					? { height: [0, height], marginTop: [0, gap], opacity: [0, 1] }
					: { height: [height, 0], marginTop: [gap, 0], opacity: [1, 0] },
				{ duration: 0.32, ease: [0.22, 1, 0.36, 1] }
			);
			if (open) {
				void go.finished.then(() => ['height', 'margin-top', 'opacity', 'overflow'].forEach((p) => node.style.removeProperty(p))).catch(() => {});
			}
		});
		return { duration: 0 };
	}

	// ── hidden tab ──────────────────────────────────────────────────────────
	// A hidden tab freezes animation frames while lines keep changing, and whatever
	// queued up would all play at once on return. Drop it and place everything.
	let quietUntil = 0;
	let stageFadeRun: AnimationPlaybackControls | undefined;
	function visibility() {
		const hidden = visuallyHidden();
		if (!hidden) quietUntil = performance.now() + QUIET;
		stageFadeRun?.stop();
		stageFadeRun = undefined;
		if (stage) stage.style.opacity = '';
		driftRun?.stop();
		drift.jump(0);
		if (!hidden && lines.length > 0) {
			fadeRun?.stop();
			fade.set(1);
			if (region) region.style.opacity = '';
		}
		region.classList.remove('travelling', 'entering', 'solo');
		[...waves.keys()].forEach(settle);
		rows().forEach((el) => rowOf(el).y.jump(lastS));
	}

	// ── browsing ────────────────────────────────────────────────────────────
	function release() {
		cancelAnimationFrame(scrollFrame); scrollFrame = 0; pendingScroll = 0;
		clearTimeout(timer);
		manual = null;
	}

	$effect(() => {
		void place;
		void lyricMode;
		untrack(release);
	});
	$effect(() => {
		void place;
		void lyricMode;
		if (calm() || visuallyHidden()) {
			stageFadeRun?.stop();
			stageFadeRun = undefined;
			if (stage) stage.style.opacity = '';
			return;
		}
		stageFadeRun?.stop();
		stage.style.opacity = '0'; // before the next paint, so the re-placed lines are never seen
		stageFadeRun = animate(stage, { opacity: [0, 1] }, { duration: 0.5 });
		void stageFadeRun.finished.then(() => {
			if (stage) stage.style.opacity = '';
		}).catch(() => {});
	});

	function scrollLines(delta: number) {
		if (!Number.isFinite(delta) || lyricMode === 'single') return;
		pendingScroll += delta;
		if (scrollFrame) return;
		scrollFrame = requestAnimationFrame(() => {
			scrollFrame = 0;
			const delta = pendingScroll;
			pendingScroll = 0;
			const els = rows();
			if (!els.length || (lyricMode as LyricMode) === 'single') return;
			const { follow, floor, ceil } = layout(els, active, stage.clientHeight, null, holding);
			manual = Math.max(floor, Math.min(ceil, (manual ?? follow) - delta));
			rest();
		});
	}
	// back to following after browsing (BROWSE_REST_MS), but never while a finger is still down
	function rest() {
		clearTimeout(timer);
		timer = setTimeout(() => (drag ? rest() : (manual = null)), BROWSE_REST_MS);
	}

	let drag: { id: number; start: number; y: number; moved: boolean } | null = null;
	function pointerdown(e: PointerEvent) {
		if (!e.isPrimary || e.button !== 0) return;
		drag = { id: e.pointerId, start: e.clientY, y: e.clientY, moved: false };
	}
	function pointermove(e: PointerEvent) {
		if (!drag || e.pointerId !== drag.id) return;
		if (!drag.moved && Math.abs(e.clientY - drag.start) < 3) return;
		drag.moved = true;
		scrollLines(drag.y - e.clientY);
		drag.y = e.clientY;
	}
	function pointerend(e: PointerEvent) {
		if (e.pointerId === drag?.id) drag = null;
	}

	$effect(() => () => { stageFadeRun?.stop(); cancelAnimationFrame(scrollFrame); clearTimeout(timer); clearTimeout(modeFadeTimer); clearTimeout(enterTimer); });
</script>

{#snippet boxes(text: string, start: number, on: boolean)}
	{@const list = words(text)}
	{#each list as word, w (w)}<span class="word" class:note={isNote(word.text)} class:loose={LOOSE.test(word.text)} data-delay={delay(w, list.length, start)}>{word.text}{#if on}<span class="glow" aria-hidden="true">{word.text}</span>{/if}</span>{word.space ? ' ' : ''}{/each}
{/snippet}

{#snippet chunk(part: Part, i: number, lit: boolean, count: number, romanized: boolean)}<span class="word" class:unsung={i === voice && elapsedMs < part.t} class:note={isNote(part.text)} class:loose={LOOSE.test(part.text)} data-delay={delay(part.k, count, romanized ? 80 + ROW : 80)}>{part.text}{#if lit}<span class="glow" aria-hidden="true">{part.text}</span>{/if}</span>{/snippet}

<svelte:document onvisibilitychange={syncVisibility} />
<svelte:window onpointermove={pointermove} onpointerup={pointerend} onpointercancel={pointerend} />

<main
	class="lyric-container"
	bind:this={stage}
	class:settled
	class:single={lyricMode === 'single'}
	class:waiting={!open || !positioned}

	style:width={`${width}%`}
	onpointerdown={pointerdown}
>
	<div class="lyric-region" bind:this={region}>
				{#each lines as line, i (i)}
					{@const lit = i === current || i === before}
					{@const text = line.text?.trim() ? line.text : (line.words?.map((w) => w.text).join('') ?? '')}
					{@const rest = !!line.blank}
					{@const romanized = !rest && showRoma && !!line.roma}
					<div class="line" class:unlit={synced && i !== voice} class:romanized class:past-blank={manual === null && i < cutoff} class:spent={rest && lyricMode === 'scroll' && manual === null && i < current - 1}>
							{#if romanized}
								<p class="sub roma" in:reveal={{ open: true }} out:reveal={{ open: false }}>{@render boxes(line.roma ?? '', 80, lit)}</p>
							{/if}
							<p class="text">
								{#if rest}
									{@const counts = lyricMode === 'scroll' && !!lines[i + 1] && lines[i + 1].t - line.t > COUNTDOWN_MIN_BLANK_MS}
									<!-- the active blank shows the countdown; once the next line takes over it fades back
									     to the note and stays for one more line change, so the new active line is not left at the top -->
									{@const dots = counts && i === current ? countdownDots(lines[i + 1].t, elapsedMs) : 0}
									<span class="interlude" class:counting={dots > 0}>
										<span class="word note" data-delay={delay(0, 1)} role="img" aria-label="Instrumental">♪</span>
										{#if counts}
											<CountdownDots nextMs={lines[i + 1]?.t ?? 0} positionMs={elapsedMs} {playing} active={i === current} />
										{/if}
									</span>
								{:else if karaoke && line.words?.length}
									{@const timed = timedTokens(line.words)}
									{#each joinWords(timed) as group, g (g)}{#if typeof group === 'string'}{group}{:else if group.length > 1}<span class="joined">{#each group as part (part.k)}{@render chunk(part, i, lit, timed.length, romanized)}{/each}</span>{:else}{@render chunk(group[0], i, lit, timed.length, romanized)}{/if}{/each}
								{:else}
									{@render boxes(text, romanized ? 80 + ROW : 80, lit)}
								{/if}
							</p>
							{#if !rest && showTr && line.tr}
								<p class="sub tr" in:reveal={{ open: true }} out:reveal={{ open: false }}>{@render boxes(line.tr, 80 + ROW * (romanized ? 2 : 1), lit)}</p>
							{/if}
					</div>
				{/each}
	</div>
</main>
