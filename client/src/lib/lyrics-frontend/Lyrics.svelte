<script lang="ts">
	import { animate, motionValue, type AnimationPlaybackControls, type MotionValue } from 'motion';
	import { onMount, untrack } from 'svelte';
	import type { LyricMode, LyricAnimation, Line, Place, VerticalPlace, TimedWord } from './types';
	import { isNote, words } from './words';
	import { ahead, wordAhead, countdownDots, COUNTDOWN_MIN_BLANK_MS, BROWSE_REST_MS, REPLAY_MS } from './timing';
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
		vpos?: VerticalPlace;
		width: number; // percent of the stage
		/** Playback position in seconds, for word-synced highlighting. */
		elapsed?: number;
		/** Lines before this index are faded out (blank-line cutoff). */
		cutoff?: number;
		karaoke?: boolean;
		lyricAnimation?: LyricAnimation;
		lyricMode?: LyricMode;
		/** True while the overlay page itself is hidden (paused / manual hide). */
		hidden?: boolean;
		/** Wait until the song metadata has completed its entrance before drawing lyrics. */
		songInfoReady?: boolean;
		/**
		 * Wait until the playback position can be trusted before drawing. Right after a song change
		 * the first position can be a stale replay; drawing at it and then correcting would scroll
		 * across the whole song in front of the person.
		 */
		positionReady?: boolean;
	};
	let { lines, active, playing = false, showRoma, showTr, zoom, place, vpos = 'bottom', width, elapsed = 0, cutoff = -1, karaoke = true, lyricAnimation = 'bounce', lyricMode = 'scroll', hidden = false, songInfoReady = true, positionReady = true }: Props = $props();

	// Nothing is drawn, or even laid out, until the page says the first draw can be the real one.
	const open = $derived(songInfoReady && positionReady);

	const elapsedMs = $derived(elapsed * 1000);
	const wordElapsedMs = $derived(wordAhead(elapsedMs));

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
		focusFollow: { type: 'spring', visualDuration: 0.9, bounce: 0 },
		browse: { type: 'spring', visualDuration: 0.3, bounce: 0 },
		seek: { type: 'spring', visualDuration: 0.65, bounce: 0 },
		focusSeek: { type: 'spring', visualDuration: 0.95, bounce: 0 }
	} as const;
	const RIPPLE = 0.045; // seconds between neighbouring lines
	const FOCUS_RIPPLE = 0.07; // gentler ripple in focus mode
	const FOCUS_SCALE = 0.56; // matches `.lyric-container.focus .line > .line-body` scale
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
	// Word-synced chunks → display tokens with continuous start..end intervals
	// for smooth Apple-Music-style left-to-right fill.
	function timedTokens(chunks: TimedWord[], nextLineMs?: number): { text: string; word: boolean; t: number; end: number }[] {
		const tokens: { text: string; word: boolean; t: number; end: number }[] = [];
		for (const chunk of chunks) {
			for (const part of chunk.text.match(/\s+|[^\s]+/g) ?? []) {
				tokens.push({ text: part, word: !/^\s+$/.test(part), t: chunk.t, end: chunk.t });
			}
		}
		for (let idx = 0; idx < tokens.length; idx++) {
			const tok = tokens[idx];
			if (!tok.word) continue;
			let nextT: number | undefined;
			for (let j = idx + 1; j < tokens.length; j++) {
				if (tokens[j].word && tokens[j].t > tok.t) {
					nextT = tokens[j].t;
					break;
				}
			}
			if (nextT !== undefined) {
				tok.end = Math.max(tok.t + 120, Math.min(nextT, tok.t + 3500));
			} else {
				const est = Math.min(1200, Math.max(240, tok.text.length * 80));
				const cap = nextLineMs && nextLineMs > tok.t + 120 ? Math.min(nextLineMs, tok.t + 3500) : tok.t + est;
				tok.end = Math.max(tok.t + 120, Math.min(cap, tok.t + est * 1.5));
			}
		}
		return tokens;
	}
	// Maps a line's word-synced intervals onto its romanized row so both the
	// romanized line and the original script sweep in sync during karaoke mode.
	function romaTokens(
		roma: string,
		srcTokens: { text: string; word: boolean; t: number; end: number }[]
	): { text: string; word: boolean; t: number; end: number }[] {
		const out: { text: string; word: boolean; t: number; end: number }[] = [];
		for (const part of roma.match(/\s+|[^\s]+/g) ?? []) {
			out.push({ text: part, word: !/^\s+$/.test(part), t: 0, end: 0 });
		}
		const srcWords = srcTokens.filter((tok) => tok.word);
		const romaWords = out.filter((tok) => tok.word);
		if (!srcWords.length || !romaWords.length) return out;

		const totalSrcChars = srcWords.reduce((sum, tok) => sum + Math.max(1, tok.text.length), 0);
		const totalRomaChars = romaWords.reduce((sum, tok) => sum + Math.max(1, tok.text.length), 0);
		const timeAt = (ratio: number): number => {
			const target = Math.max(0, Math.min(1, ratio)) * totalSrcChars;
			let acc = 0;
			for (const tok of srcWords) {
				const len = Math.max(1, tok.text.length);
				if (target <= acc + len) {
					const local = (target - acc) / len;
					return tok.t + (tok.end - tok.t) * local;
				}
				acc += len;
			}
			return srcWords[srcWords.length - 1].end;
		};

		let acc = 0;
		for (const tok of romaWords) {
			const len = Math.max(1, tok.text.length);
			const start = timeAt(acc / totalRomaChars);
			acc += len;
			const end = timeAt(acc / totalRomaChars);
			tok.t = Math.round(start);
			tok.end = Math.max(tok.t + 120, Math.round(end));
		}
		return out;
	}
	// Scripts written without spaces have no word to keep whole: they may wrap.
	const LOOSE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}]/u;
	type Part = { text: string; t: number; end: number; k: number };
	// Timed chunks with no space between them (syllables) are one word.
	function joinWords(tokens: { text: string; word: boolean; t: number; end: number }[]): (Part[] | string)[] {
		const out: (Part[] | string)[] = [];
		tokens.forEach(({ text, word, t, end }, k) => {
			const last = out.at(-1);
			if (!word) out.push(text);
			else if (Array.isArray(last) && !LOOSE.test(text)) last.push({ text, t, end, k });
			else out.push([{ text, t, end, k }]);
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
	const visuallyHidden = () => hidden || document.hidden || document.body.classList.contains('lyrics-window-hidden');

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

	// Karaoke lights only what has been sung (advanced by a quarter of the active-line lead).
	// Keep `voice` on the previous line until its last word finishes filling (or
	// the active line starts) so it never blurs or darkens mid-word.
	const synced = $derived(karaoke && lines.some((line) => line.words?.length));
	function lineWordEndMs(i: number): number {
		const line = lines[i];
		if (!line?.words?.length) return line?.t ?? 0;
		const tokens = timedTokens(line.words, lines[i + 1]?.t);
		let maxEnd = line.t;
		for (let j = 0; j < tokens.length; j++) {
			if (tokens[j].word && tokens[j].end > maxEnd) maxEnd = tokens[j].end;
		}
		return maxEnd;
	}
	const voice = $derived.by(() => {
		if (!synced) return current;
		if (current > 0 && lines[current - 1]?.words?.length) {
			const prevEnd = lineWordEndMs(current - 1);
			const nextStart = lines[current]?.t ?? Infinity;
			if (wordElapsedMs < Math.min(prevEnd, nextStart)) return current - 1;
		}
		return wordElapsedMs < (lines[current]?.t ?? 0) ? current - 1 : current;
	});

	// Scroll/focus modes: during a blank line the next line stays hidden until the countdown starts.
	const holding = $derived(
		lyricMode !== 'single' &&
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
		const isHidden = visuallyHidden();
		if (isHidden === wasHidden) return;
		wasHidden = isHidden;
		visibility();
		if (!isHidden) {
			invalidateLayout();
			layoutTick++;
		}
	}

	$effect(() => {
		void hidden;
		if (!stage) return;
		untrack(syncVisibility);
	});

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
	let lastVpos = untrack(() => vpos);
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
		if (!hasLyrics && stage) {
			stage.closest<HTMLElement>('.window')?.style.removeProperty('--center-dock-y');
		}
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
		const m = measure(els);
		const idx = (i: number) => Math.min(Math.max(i, 0), els.length - 1);
		const top = (i: number) => m.tops[idx(i)];
		const bottom = (i: number) => m.tops[idx(i)] + m.heights[idx(i)];
		const middle = (i: number) => m.tops[idx(i)] + m.heights[idx(i)] / 2;
		const single = lyricMode === 'single';
		const focusMode = lyricMode === 'focus';
		// the bottom of the group when line `i` is in the middle of the three
		// In focus mode the line below `i` is scaled to FOCUS_SCALE anchored at its top,
		// so use its visual bottom instead of its unscaled layout box.
		const slot = (i: number) => {
			if (i + 1 < els.length) {
				return focusMode ? top(i + 1) + m.heights[i + 1] * FOCUS_SCALE : bottom(i + 1);
			}
			return bottom(i);
		};
		// room under/above the group, so descenders and the feather never reach the edge of the box
		// Single mode rests the active line itself on the anchor edge, in every position.
		const tail = m.tailFont * (single ? 0.25 : 0.6);
		// before the first line, the first line waits at the focus
		const focus = Math.max(index, 0);
		const groupBottom = single || hold ? bottom(focus) : slot(focus);
		const anchor = groupBottom + tail;
		let follow: number;
		let ceil: number;
		let floor: number;
		if (vpos === 'top') {
			// Lyrics hang directly under the top song-info bar. When the line
			// above `focus` is hidden by blank-line cutoff (or `focus` itself is
			// a mid-song/trailing blank note), anchor `focus` directly at `tail`
			// so the gap matches bottom position identically.
			const prevHidden = browsing === null && focus > 0 && (focus - 1 < cutoff || !!lines[focus]?.blank);
			const leadIdx = single || hold || focus === 0 || prevHidden ? focus : focus - 1;
			// In focus mode the line above `focus` is scaled to FOCUS_SCALE anchored at its
			// bottom, so use its visual top to keep the exact same gap under song-info.
			const leadTop =
				focusMode && leadIdx === focus - 1
					? top(leadIdx) + m.heights[leadIdx] * (1 - FOCUS_SCALE)
					: top(leadIdx);
			follow = tail - leadTop;
			ceil = tail - top(0);
			floor = tail - top(els.length - 1);
		} else if (vpos === 'center') {
			// Middle center: active line centred vertically on the screen.
			const centre = window.innerHeight / 2 - m.stageTop;
			follow = centre - middle(focus);
			ceil = centre - middle(0);
			floor = centre - middle(els.length - 1);
		} else {
			follow = view - anchor;
			ceil = view - tail - slot(0);
			floor = view - tail - slot(els.length - 1);
		}
		const S = browsing === null ? follow : Math.min(ceil, Math.max(floor, browsing));
		return { S, groupBottom, follow, floor, ceil, tail };
	}

	// The mask: solid over the active line, softening across the previous and next
	// lines, and clear only beyond them. Measured from the resting layout, so browsing does not move it.
	function feather(tops: number[], heights: number[], index: number, follow: number, groupBottom: number, tail: number, hold: boolean) {
		const i = Math.min(Math.max(index, 0), tops.length - 1);
		const top = tops[i] + follow;
		// a held blank has nothing under it: keep the mask solid there, so its rise is not cut
		const end = top + heights[i] + (hold ? tail : 0);
		const prevVisTop = i > 0 ? tops[i - 1] + (lyricMode === 'focus' ? heights[i - 1] * (1 - FOCUS_SCALE) : 0) : 0;
		const above = i > 0 ? tops[i] - prevVisTop : heights[i];
		const last = Math.max(groupBottom + follow, end);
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
		for (const row of els.flatMap((el) => [...el.querySelectorAll<HTMLElement>(':scope > .line-body > p')])) {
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
		const { S, groupBottom, follow, tail } = layout(els, index, view, browsing, holding && browsing === null);
		const focus = Math.max(index, 0);
		const shown = (i: number) => {
			const around = lyricMode === 'single' ? 0 : 1; // lines shown each side of the active one
			return Math.abs(i - focus) <= around;
		};
		// read everything first, then write, so the browser lays out once
		const { tops, heights, stageTop } = measure(els);

		// for zoom to scale around: top of the active line in top mode, screen centre, or bottom of kept lines
		drawnAt =
			vpos === 'top'
				? tops[Math.min(focus, tops.length - 1)] + follow
				: vpos === 'center'
					? window.innerHeight / 2 - stageTop
					: groupBottom + follow;
		const hold = holding && browsing === null;
		feather(tops, heights, index, follow, groupBottom, tail, hold);
		const relaid =
			!same(tops, lastTops) ||
			view !== lastView ||
			place !== lastPlace ||
			vpos !== lastVpos ||
			lyricMode !== lastMode;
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
		const still = calm() || visuallyHidden() || performance.now() < quietUntil;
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

		const focusMode = lyricMode === 'focus';
		const followSpring = focusMode ? SPRING.focusFollow : SPRING.follow;
		const seekSpring = focusMode ? SPRING.focusSeek : SPRING.seek;
		const stepRipple = focusMode ? FOCUS_RIPPLE : RIPPLE;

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
				row.y.jump(S + (vpos === 'top' ? -ENTER : ENTER));
				glide(row, S, { duration: ENTER_TIME, ease: ENTER_EASE }, entering(i));
			} else {
				// the ripple: a line already moving just retargets, so it never stops and waits again
				const moving = row.y.isAnimating() && now >= row.start;
				const wait = mode === 'step' && !moving ? stepRipple * Math.min(Math.max(i - index, 0), RIPPLE_ROWS) : 0;
				glide(row, S, followSpring, wait);
			}

			// look: app.css does the fading
			// a line that would hang over the edge of the box fades out whole, so none is ever cut
			const visTop =
				focusMode && browsing === null && i < focus ? tops[i] + h * (1 - FOCUS_SCALE) : tops[i];
			const visBottom =
				focusMode && browsing === null && i > focus ? tops[i] + h * FOCUS_SCALE : tops[i] + h;
			const whole = visTop + S >= -4 && visBottom + S <= view + 4;
			if (shown(i)) {
				regionTop = Math.min(regionTop, visTop + follow);
				regionBottom = Math.max(regionBottom, visBottom + follow);
			}
			if (entrance) el.style.setProperty('--enter-delay', `${entering(i)}s`);
			// the held line keeps its place in the layout; it is only not painted
			const held = holding && browsing === null && i === index + 1;
			// middle keeps the blank centred, so the block stays put at the countdown: scroll the new line in by itself
			const arriving = !held && el.classList.contains('held') && mode === 'none' && !still;
			el.classList.toggle('held', held);
			if (arriving) {
				row.y.jump(S + h);
				glide(row, S, followSpring);
			}
			el.dataset.look = browsing !== null ? 'browsing' : i === index ? 'active' : shown(i) && whole && !held ? 'near' : 'far';
		}

		// where the lyrics rest, in the stage's coordinates: LyricControl uses it as the hover area
		region.dataset.top = String(Math.max(0, regionTop));
		region.dataset.bottom = String(Math.min(view, regionBottom));

		// In middle-center mode, dock SongInfo & LyricControl right below the visible centered lyrics.
		const win = stage.closest<HTMLElement>('.window');
		if (win) {
			if (vpos === 'center' && Number.isFinite(regionBottom)) {
				const dockH = win.querySelector<HTMLElement>('.song-info')?.offsetHeight || 40;
				const y = Math.min(
					Math.max(0, view - dockH),
					Math.max(view * 0.5 + 24, regionBottom + 18)
				);
				win.style.setProperty('--center-dock-y', `${Math.round(y)}px`);
			} else {
				win.style.removeProperty('--center-dock-y');
			}
		}

		if (jump) {
			carry(from, mode === 'browse' ? SPRING.browse : mode === 'release' ? followSpring : seekSpring, push);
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
		lastVpos = vpos;
		lastMode = lyricMode;
	}

	$effect(() => {
		void zoom; void showRoma; void showTr; void width; void lyricMode; void place; void vpos;
		invalidateLayout();
	});

	$effect(() => {
		// everything that can change where lines should be
		void lines;
		void layoutTick;
		void hidden;
		void zoom;
		void showRoma;
		void showTr;
		void place;
		void vpos;
		void lyricMode;
		void holding;
		void cutoff;
		const index = active;
		const browsing = manual;
		if (!ready || !open || hidden) return;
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
		if (ratio === 1 || !ready || calm()) return;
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
			const to = glow ? { opacity: '0' } : { transform: 'translateY(0px) scale(1) rotate(0deg)' };
			if (glow ? Number(from) < 0.01 : from === 'none') return;
			// plain WAAPI: it blends a mid-wave matrix into rest, and leaves no inline style behind
			const animation = el.animate([glow ? { opacity: from } : { transform: from }, to], { duration: SETTLE * 1000, easing: 'ease-out' });
			settling.add(animation);
			void animation.finished.catch(() => {}).finally(() => settling.delete(animation));
		});
	}

	// every style ends at rest. `k` (0..1) shrinks how far a squeezed wave reaches.
	type WaveSpec = {
		frames: (k: number) => string[];
		clipPath?: (k: number) => string[];
		opacity?: number[];
		duration: number;
		times: number[];
		ease: [number, number, number, number][];
		/** Hold the first frame during the stagger delay (used by `slide`). */
		backwards?: boolean;
	};
	const WAVES: Record<Exclude<LyricAnimation, 'none'>, WaveSpec> = {
		bounce: {
			frames: (k) => ['translateY(0em)', `translateY(${-0.4 * k}em)`, 'translateY(0em)'],
			duration: 1.2,
			times: [0, 0.35, 1],
			ease: [[0.3, 0.5, 0.3, 1], [0.4, 0, 0.15, 1]]
		},
		wave: {
			frames: (k) => [
				'translateY(0em) rotate(0deg) scale(1)',
				`translateY(${-0.3 * k}em) rotate(${-3.2 * k}deg) scale(${1 + 0.07 * k})`,
				`translateY(${0.04 * k}em) rotate(${1.4 * k}deg) scale(${1 - 0.015 * k})`,
				'translateY(0em) rotate(0deg) scale(1)'
			],
			duration: 1.25,
			times: [0, 0.32, 0.68, 1],
			ease: [[0.25, 0.8, 0.3, 1], [0.42, 0, 0.38, 1], [0.35, 0, 0.2, 1]]
		},
		slide: {
			// Single continuous sunrise glide from hidden behind the baseline
			// straight into rest: one unbroken ease-out curve with zero mid-step
			// hitch or bounce, using `polygon(...)` so descenders and glow never clip.
			frames: (k) => [`translateY(${0.95 * k}em)`, 'translateY(0em)'],
			clipPath: () => [
				'polygon(-200% -200%, 300% -200%, 300% 0%, -200% 0%)',
				'polygon(-200% -200%, 300% -200%, 300% 155%, -200% 155%)'
			],
			opacity: [0, 1],
			duration: 1.05,
			times: [0, 1],
			ease: [[0.16, 1, 0.3, 1]],
			backwards: true
		}
	};
	// When the clock is corrected the active line can step back a line and forward again. That is
	// the same line coming back, not a new one: it must not replay its wave a second time.
	const played = new WeakMap<HTMLElement, { at: number; kind: LyricAnimation }>();
	// Line-level staggered wave across all lines (both line-synced and word-synced).
	// Animates `transform` on `.word` independently of Apple Music's `--fill` /
	// `--fill-glow` on `.word-fill`, so the two never race or contend.
	$effect(() => {
		if (lyricAnimation === 'none') {
			[...waves.keys()].forEach(settle);
			return;
		}
		const spec = WAVES[lyricAnimation];
		if (!spec) return;
		const { frames, clipPath, opacity, duration, times, ease, backwards } = spec;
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
		const reach = waveReach(scale);
		const pose = frames(reach);
		const clip = clipPath?.(reach);
		const keyframes = {
			transform: pose,
			...(clip ? { clipPath: clip } : {}),
			...(opacity ? { opacity } : {})
		};
		const glowFrames = times.length === 4 ? [0, 1, 0.45, 0] : [0, 1, 0];
		const glowTimes = times.length === 2 ? [0, 0.35, 1] : times;
		const glowEase = times.length === 2 ? ([[0.3, 0.5, 0.3, 1], [0.4, 0, 0.15, 1]] as [number, number, number, number][]) : ease;

		const start = performance.now();
		played.set(row, { at: start, kind: lyricAnimation });
		const running = els.flatMap((word) => {
			const delay = (Number(word.dataset.delay) / 1000) * scale;
			// Word-synced words drive `.glow` from their vocal timestamps below so
			// the glow always respects word sync instead of firing early on stagger.
			// When Glow Effect is disabled (`fancyOff`), keep the word slide/bounce
			// wave intact and skip only the glow layer.
			const glow =
				untrack(fancyOff) || word.classList.contains('synced-word')
					? null
					: word.querySelector<HTMLElement>('.glow');
			const at = start + delay * 1000;
			// a transform string (not `y`) keeps this independent of anything else moving the word
			const bounce = animate(
				word,
				keyframes,
				{ duration: duration * scale, delay, times, ease, ...(backwards ? { fill: 'backwards' as const } : {}) }
			);
			if (!glow) return [{ go: bounce, at, el: word, glow: false }];
			return [
				{ go: bounce, at, el: word, glow: false },
				{ go: animate(glow, { opacity: glowFrames }, { duration: duration * scale, delay, times: glowTimes, ease: glowEase }), at, el: glow, glow: true }
			];
		});
		waves.set(row, running);
	});
	$effect(() => () => { waves.forEach((list) => list.forEach(({ go }) => go.cancel())); settling.forEach(a => a.cancel()); });

	// ── Apple-Music-style smooth left-to-right word sync fill ──────────────
	// Drives `--fill` (0..1) and `--fill-glow` on `.word-fill` at 60 fps on the
	// active vocal line (advanced by WORD_SYNC_LEAD_MS = SCROLL_LEAD_MS / 4).
	// Keeps `--lift` at 0 whenever a staggered wave preset is active so CSS
	// `translate` never fights the line-level WAAPI `transform` wave.
	$effect(() => {
		const isSynced = synced;
		const v = voice;
		const baseWordMs = wordElapsedMs;
		const isPlaying = playing;
		const animKind = lyricAnimation;
		const noFancy = fancyOff();
		void lines;
		void layoutTick;
		void hidden;
		if (!isSynced || !region) return;

		const allRows = rows();
		for (let i = 0; i < allRows.length; i++) {
			if (i === v) continue;
			const targetFill = i < v ? '1' : '0';
			const wordsInRow = allRows[i].querySelectorAll<HTMLElement>('.synced-word');
			for (let j = 0; j < wordsInRow.length; j++) {
				const w = wordsInRow[j];
				if (w.style.getPropertyValue('--fill') !== targetFill) {
					w.style.setProperty('--fill', targetFill);
					w.style.setProperty('--lift', '0');
					w.style.setProperty('--fill-glow', '0');
				}
				const g = w.querySelector<HTMLElement>('.glow');
				if (g && g.style.opacity && g.style.opacity !== '0') g.style.opacity = '0';
			}
		}

		const activeRow = allRows[v];
		if (!activeRow || visuallyHidden()) return;
		const timedWords = [...activeRow.querySelectorAll<HTMLElement>('.synced-word')].map((el) => ({
			el,
			glowEl: el.querySelector<HTMLElement>('.glow'),
			start: Number(el.dataset.start) || 0,
			end: Number(el.dataset.end) || 0
		}));
		if (!timedWords.length) return;
		const rowEndMs = timedWords.reduce((m, w) => Math.max(m, w.end), 0);
		const allowGlow = !noFancy && !calm();
		// Only apply subtle word-sync `--lift` when no staggered wave preset owns `.word` motion.
		const useLift = animKind === 'none' && !calm();

		const paintAt = (posMs: number) => {
			// Keep the finishing line crisp & unblurred until its final word finishes filling.
			const stillSinging = posMs < rowEndMs;
			activeRow.classList.toggle('singing', stillSinging);
			if (v !== current) {
				activeRow.classList.toggle('unlit', !stillSinging);
			}
			for (let j = 0; j < timedWords.length; j++) {
				const { el, glowEl, start, end } = timedWords[j];
				const span = Math.max(1, end - start);
				const p = posMs <= start ? 0 : posMs >= end ? 1 : (posMs - start) / span;
				const lift = !useLift || p <= 0 ? 0 : p >= 1 ? 0.35 : Math.sin(p * Math.PI) * 0.85 + p * 0.35;
				const glowEnd = Math.max(end, start + 240) + 160;
				const glow =
					allowGlow && posMs > start && posMs < glowEnd
						? Math.sin(((posMs - start) / (glowEnd - start)) * Math.PI)
						: 0;
				el.style.setProperty('--fill', p.toFixed(4));
				el.style.setProperty('--lift', lift.toFixed(3));
				el.style.setProperty('--fill-glow', glow.toFixed(3));
				if (glowEl) glowEl.style.opacity = glow > 0.005 ? glow.toFixed(3) : '0';
			}
		};

		paintAt(baseWordMs);
		if (!isPlaying) return;
		const startedAt = performance.now();
		let frame = 0;
		const tick = (now: number) => {
			if (visuallyHidden()) return;
			const posMs = baseWordMs + Math.min(now - startedAt, 1500);
			paintAt(posMs);
			frame = requestAnimationFrame(tick);
		};
		frame = requestAnimationFrame(tick);
		return () => cancelAnimationFrame(frame);
	});

	// romaji and translation rows grow and shrink in place instead of popping in
	// (`transition:` always reports "both", so this is wired up as separate in: and out:)
	function reveal(node: HTMLElement, { open }: { open: boolean }) {
		// rows far off screen just appear or vanish: nobody sees them move
		if (calm() || !node.closest('.line.near')) return { duration: 0 };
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
		void vpos;
		void lyricMode;
		untrack(release);
	});
	$effect(() => {
		void place;
		void vpos;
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

{#snippet chunk(part: Part, i: number, lit: boolean, count: number, start: number)}<span class="word synced-word" class:note={isNote(part.text)} class:loose={LOOSE.test(part.text)} data-start={part.t} data-end={part.end} data-delay={delay(part.k, count, start)} style:--fill={i < voice ? 1 : 0}><span class="word-fill">{part.text}</span>{#if lit}<span class="glow" aria-hidden="true">{part.text}</span>{/if}</span>{/snippet}

<svelte:document onvisibilitychange={syncVisibility} />
<svelte:window onpointermove={pointermove} onpointerup={pointerend} onpointercancel={pointerend} />

<main
	class="lyric-container"
	bind:this={stage}
	class:settled
	class:single={lyricMode === 'single'}
	class:focus={lyricMode === 'focus'}
	class:waiting={!open || !positioned}

	style:width={`${width}%`}
	onpointerdown={pointerdown}
>
	<div class="lyric-region" bind:this={region}>
				{#each lines as line, i (i)}
					{@const lit = i === current || i === before || (synced && i === voice)}
					{@const text = line.text?.trim() ? line.text : (line.words?.map((w) => w.text).join('') ?? '')}
					{@const rest = !!line.blank}
					{@const romanized = !rest && showRoma && !!line.roma}
					<div class="line" data-side={i < current ? 'above' : i > current ? 'below' : 'active'} class:blank={rest} class:singing={synced && i === voice} class:unlit={synced && i !== voice} class:romanized class:past-blank={manual === null && i < cutoff} class:spent={rest && lyricMode !== 'single' && manual === null && i < current - 1}>
						<div class="line-body">
							{#if romanized}
								<p class="sub roma" in:reveal={{ open: true }} out:reveal={{ open: false }}>
									{#if synced && line.words?.length}
										{@const romaTimed = romaTokens(line.roma ?? '', timedTokens(line.words, lines[i + 1]?.t))}
										{#each joinWords(romaTimed) as group, g (g)}{#if typeof group === 'string'}{group}{:else if group.length > 1}<span class="joined">{#each group as part (part.k)}{@render chunk(part, i, lit, romaTimed.length, 80)}{/each}</span>{:else}{@render chunk(group[0], i, lit, romaTimed.length, 80)}{/if}{/each}
									{:else}
										{@render boxes(line.roma ?? '', 80, lit)}
									{/if}
								</p>
							{/if}
							<p class="text">
								{#if rest}
									{@const counts = !!lines[i + 1] && lines[i + 1].t - line.t >= COUNTDOWN_MIN_BLANK_MS}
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
									{@const timed = timedTokens(line.words, lines[i + 1]?.t)}
									{#each joinWords(timed) as group, g (g)}{#if typeof group === 'string'}{group}{:else if group.length > 1}<span class="joined">{#each group as part (part.k)}{@render chunk(part, i, lit, timed.length, romanized ? 80 + ROW : 80)}{/each}</span>{:else}{@render chunk(group[0], i, lit, timed.length, romanized ? 80 + ROW : 80)}{/if}{/each}
								{:else}
									{@render boxes(text, romanized ? 80 + ROW : 80, lit)}
								{/if}
							</p>
							{#if !rest && showTr && line.tr}
								<p class="sub tr" in:reveal={{ open: true }} out:reveal={{ open: false }}>{@render boxes(line.tr, 80 + ROW * (romanized ? 2 : 1), lit)}</p>
							{/if}
						</div>
					</div>
				{/each}
	</div>
</main>
