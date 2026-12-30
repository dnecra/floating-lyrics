<script lang="ts">
	import { ahead, COUNTDOWN_MS } from './timing';

	type Props = {
		/** Timestamp of the line the countdown runs toward. */
		nextMs: number;
		/** Latest playback position, in milliseconds. */
		positionMs: number;
		playing: boolean;
		/** True for the blank line that is active right now. */
		active: boolean;
	};
	let { nextMs, positionMs, playing, active }: Props = $props();

	let host = $state<HTMLElement | undefined>(undefined);
	const dots = () => [...(host?.querySelectorAll<HTMLElement>('i') ?? [])];

	// Smoothstep: each dot leaves and lands softly instead of starting and stopping at speed.
	const smooth = (q: number) => q * q * (3 - 2 * q);

	// One value per dot, written straight to the elements: 0 at rest, 1 fully lit.
	function paint(els: HTMLElement[], progress: number) {
		els.forEach((dot, n) => {
			// each dot fills over its own second, overlapping the next one a little so the
			// row keeps moving instead of stepping from dot to dot
			const span = n === els.length - 1 ? 1 : 1.1;
			const q = Math.min(1, Math.max(0, (progress * els.length - n) / span));
			dot.style.setProperty('--q', smooth(q).toFixed(3));
		});
	}

	// The clock ticks about once a second, so between samples the position is carried
	// forward locally: the fill runs every frame instead of jumping on each tick.
	$effect(() => {
		const base = positionMs;
		const isPlaying = playing;
		const isActive = active;
		const els = dots();
		if (!els.length) return;
		const left = nextMs - ahead(base);
		if (!isActive || left > COUNTDOWN_MS) {
			paint(els, 0);
			return; // not counting (yet): the dots are hidden
		}
		const at = Math.min(1, Math.max(0, 1 - left / COUNTDOWN_MS));
		if (!isPlaying || left <= 0) {
			paint(els, at); // a pause freezes the countdown; a finished one stays fully lit
			return;
		}
		paint(els, at);
		const startedAt = performance.now();
		let frame = requestAnimationFrame(function tick(now) {
			// a hidden tab stops frames: its whole absence must not count as playback
			const position = base + Math.min(now - startedAt, 1100);
			paint(els, Math.min(1, Math.max(0, 1 - (nextMs - ahead(position)) / COUNTDOWN_MS)));
			frame = requestAnimationFrame(tick);
		});
		return () => cancelAnimationFrame(frame);
	});
</script>

<span class="dots" aria-hidden="true" bind:this={host}>
	{#each [0, 1, 2] as n (n)}<i></i>{/each}
</span>
