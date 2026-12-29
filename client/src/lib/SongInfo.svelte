<script lang="ts">
	import { onDestroy } from 'svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import { cubicIn, cubicOut } from 'svelte/easing';
	import { fly } from 'svelte/transition';
	import { asset } from '$app/paths';
	import { server } from './connection.svelte.ts';
	import type { Place, VerticalPlace } from '#lyrics/types';

	type IntroCard = { title: string; artist: string; album: string };

	/** `away`: the lyric controls are taking this spot, so step aside. */
	let {
		place,
		vpos = 'bottom',
		away = false,
		showAlbum = true,
		intro = null
	}: { place: Place; vpos?: VerticalPlace; away?: boolean; showAlbum?: boolean; intro?: IntroCard | null } = $props();

	const activeCards = $derived.by(() => {
		if (intro) {
			return [
				{
					card: -1,
					title: intro.title,
					artist: intro.artist,
					album: intro.album,
					cover: '',
					coverOk: false
				}
			];
		}
		return server.presented.title ? [server.presented] : [];
	});

	// The card is a plain view of `server.presented`, which the connection publishes only once a
	// song has settled. A new `card` number slides the old card out, then the new one in.
	// Svelte runs both transitions, so there is no animation state to manage here.
	const OUT_MS = 380;
	const IN_MS = 520;
	const SLIDE_PX = 14;
	const slide = $derived(
		prefersReducedMotion.current
			? { out: { duration: 0 }, in: { duration: 0 } }
			: {
					// the old card picks up speed as it leaves, the new one slows down as it lands
					out: { y: vpos === 'top' ? -SLIDE_PX : SLIDE_PX, duration: OUT_MS, easing: cubicIn },
					in: { y: vpos === 'top' ? -SLIDE_PX : SLIDE_PX, duration: IN_MS, delay: OUT_MS, easing: cubicOut }
				}
	);
	let failedCover = $state(''); // a cover the <img> itself could not show

	// Lyric-change indicator: the circle and a short label while another lyric
	// version is fetched. Plain loading (a new song, the lyrics cache) stays
	// silent: the lyrics simply appear when they arrive.
	const MIN_SHOWN = 450; // ms the indicator stays once it has appeared
	let changeTitle = $state('Changing lyrics');
	let changeSub = $state('');
	let changeOn = $state(false);
	let changeShownAt = 0;
	let hideTimer: ReturnType<typeof setTimeout> | undefined;
	onDestroy(() => clearTimeout(hideTimer));
	$effect(() => {
		const info = server.fetchInfo;
		if (info.candidatePending) {
			clearTimeout(hideTimer);
			changeTitle = 'Changing lyrics';
			changeSub =
				info.totalCandidates != null && info.totalCandidates > 1
					? `${(((info.candidateOffset ?? -1) + 1) % info.totalCandidates) + 1}/${info.totalCandidates}`
					: '';
			if (!changeOn) changeShownAt = performance.now();
			changeOn = true;
			return;
		}
		if (!changeOn) return;
		// The request finished. With a single version there was nothing to
		// switch to: say so, briefly, instead of flashing an empty circle.
		const noOther =
			info.state !== 'failed' && info.totalCandidates != null && info.totalCandidates <= 1;
		if (noOther) changeSub = 'No other lyrics found';
		clearTimeout(hideTimer);
		hideTimer = setTimeout(
			() => (changeOn = false),
			noOther ? 1400 : Math.max(0, MIN_SHOWN - (performance.now() - changeShownAt))
		);
	});
	// scrolls the text back and forth, only when it doesn't fit on its one line
	function marquee(node: HTMLElement) {
		const run = node.firstElementChild as HTMLElement;
		let move: Animation | undefined;
		const observer = new ResizeObserver(() => {
			move?.cancel();
			const extra = run.offsetWidth - node.clientWidth;
			if (extra <= 1 || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
			const end = `translateX(${-extra}px)`;
			move = run.animate(
				[{ transform: 'none' }, { transform: 'none', offset: 0.15 }, { transform: end, offset: 0.85 }, { transform: end }],
				{ duration: Math.max(5000, extra * 45), iterations: Infinity, direction: 'alternate' }
			);
		});
		observer.observe(node);
		observer.observe(run);
		return {
			destroy() {
				observer.disconnect();
				move?.cancel();
			}
		};
	}
</script>

<div class="song-info" data-hover-area="song-info" data-pos={place} data-vpos={vpos} data-away={away} data-changing={changeOn} aria-hidden={away && !changeOn}>
	<div class="cards">
		<!-- an each, not a key block: the leaving card keeps its own song while it slides out -->
		{#each activeCards as shown (shown.card)}
			{@const albumText = shown.card === -1 || showAlbum ? shown.album : ''}
			<div class="card" in:fly={slide.in} out:fly={slide.out}>
				<div class="album-cover" class:intro-cover={shown.card === -1}>
					{#if shown.coverOk && shown.cover !== failedCover}
						<img
							src={shown.cover}
							alt=""
							onerror={() => {
								failedCover = shown.cover;
								server.log('cover failed to load');
							}}
						/>
					{:else}
						<span
							class="cover-placeholder"
							class:full={shown.card === -1}
							style:background-image={`url(${asset('icon.png')})`}
							aria-hidden="true"
						></span>
					{/if}
				</div>
				<div class="song-text">
					<p class="title" use:marquee><span class="run"><span class="word">{shown.title}</span></span></p>
					{#if shown.artist || albumText}
						<p class="artist" use:marquee><span class="run"><span class="word">{shown.artist}{#if shown.artist && albumText}<span class="sep">—</span>{/if}{albumText}</span></span></p>
					{/if}
				</div>
			</div>
		{/each}
	</div>
	<!-- Lyric-change indicator only: no loader for plain fetching or cache reads. -->
	<div class="lyrics-loader" data-visible={changeOn} aria-hidden={!changeOn}>
		<div class="loader-card">
			<div class="loader-cover" aria-hidden="true"></div>
			<div class="song-text">
				<p class="title">{changeTitle}</p>
				{#if changeSub}
					<p class="artist">{changeSub}</p>
				{/if}
			</div>
		</div>
	</div>
</div>

<style>
	/* the card and the lyric-change loader share one grid cell */
	.song-info {
		font-family: var(--lyric-font, 'Inter Tight Variable'), sans-serif;
		flex: none;
		position: relative;
		display: grid;
		grid-template: 100% / minmax(0, 1fr);
		width: 100%;
		font-weight: 700;
		line-height: 1.3;
		/* Song changes fade the card, not the whole dock, so the lyrics loader can show through. */
		opacity: 1;
		transition: opacity 0.5s ease, transform 0.16s ease, visibility 0s;
	}
	/* holds the card; during a song change the old and new one share its single cell */
	.cards {
		grid-area: 1 / 1;
		display: grid;
		grid-template: 100% / minmax(0, 1fr);
		min-width: 0;
		transition: opacity 0.22s ease-out, transform 0.22s ease-out;
	}
	.card {
		grid-area: 1 / 1;
		display: flex;
		justify-content: center;
		align-items: center;
		gap: clamp(16px, 0.833vw, 21px);
		min-width: 0;
		/* stays on its own layer, so the text is not redrawn differently as a fade starts and ends */
		will-change: opacity, transform;
		backface-visibility: hidden;
	}
	/* The lyric-change circle takes the card's spot, so the card steps aside
	   while it shows. */
	.song-info[data-changing='true'] .cards {
		opacity: 0;
		transform: translateY(-8px);
	}
	/* The control bar takes this spot: only the card steps aside. The loader is
	   transient status and must stay visible while a lyric change is running. */
	.song-info[data-away='true'] .cards {
		opacity: 0;
		transform: translateY(-8px);
		visibility: hidden;
		pointer-events: none;
		transition: opacity 0.16s ease, transform 0.16s ease, visibility 0s 0.16s;
	}
	.song-info[data-vpos='top'][data-away='true'] .cards,
	.song-info[data-vpos='top'][data-changing='true'] .cards {
		transform: translateY(8px);
	}
	@media (prefers-reduced-motion: reduce) {
		.song-info,
		.song-info[data-away='true'] .cards {
			transition: none;
		}
	}
	.song-info[data-pos='left'] {
		margin-left: 0;
	}
	.song-info[data-pos='left'] .card {
		justify-content: flex-start;
	}
	.song-info[data-pos='right'] {
		margin-right: 0;
		text-align: right;
	}
	.song-info[data-pos='right'] .card {
		flex-direction: row-reverse;
		justify-content: flex-start;
	}
	.album-cover {
		position: relative;
		flex: none;
		display: grid;
		place-items: center;
		width: var(--dock-h);
		height: var(--dock-h);
		font-size: clamp(8px, 0.5vw, 12px);
		overflow: hidden;
		border-radius: clamp(3px, 0.156vw, 4px);
		background: var(--text-bg);
	}
	.album-cover.intro-cover {
		background: transparent;
	}
	img {
		position: absolute;
		inset: 0;
		width: 100%;
		height: 100%;
		object-fit: cover;
	}
	/* the app icon stands in for a cover that is missing or took too long; a
	   background image never paints a broken-image glyph if the asset is gone */
	.cover-placeholder {
		width: 68%;
		height: 68%;
		background-position: center;
		background-repeat: no-repeat;
		background-size: contain;
	}
	/* Intro card: fill the entire album-cover box edge-to-edge (icon.png has a
	   14px transparent border on a 128px canvas, so 128% zooms it flush). */
	.cover-placeholder.full {
		width: 100%;
		height: 100%;
		background-size: 128%;
	}
	.song-text {
		min-width: 0;
	}
	.card .title {
		color: var(--ink-bright);
	}
	.title {
		font-size: clamp(12px, 0.625vw, 15px);
		font-weight: 900;
		line-height: 1.3;
	}
	.artist {
		font-size: clamp(10px, 0.521vw, 12px);
		font-weight: 600;
		margin-top: 1px;
	}
	.sep {
		display: inline-block;
		margin: 0 0.6em;
	}
	/* Centre layout: title and artist sit side by side using the same font sizes as left/right. */
	.song-info[data-pos='middle'] .song-text {
		display: flex;
		flex-direction: row;
		align-items: center;
		gap: clamp(6px, 0.417vw, 12px);
	}
	.song-info[data-pos='middle'] .title,
	.song-info[data-pos='middle'] .artist {
		white-space: nowrap;
		margin-top: 0;
	}
	.title,
	.artist {
		min-width: 0;
		overflow: hidden;
		white-space: nowrap;
	}
	.run {
		display: inline-block;
	}
	/* Loader: the same cell, size and place as the song info, fading like the lyric controls. */
	.lyrics-loader {
		grid-area: 1 / 1;
		align-self: center;
		display: flex;
		align-items: center;
		justify-content: center;
		width: 100%;
		height: 100%;
		font-size: clamp(10px, 0.521vw, 12px);
		font-weight: 600;
		line-height: 1.3;
		white-space: nowrap;
		pointer-events: none;
		opacity: 0;
		transform: translateY(10px);
		visibility: hidden;
		transition: opacity 0.22s ease-out, transform 0.22s ease-out, visibility 0s 0.22s;
	}
	.lyrics-loader[data-visible='true'] {
		opacity: 1;
		transform: translateY(0);
		visibility: visible;
		transition: opacity 0.22s ease-out, transform 0.22s ease-out, visibility 0s;
	}
	.song-info[data-pos='left'] .lyrics-loader {
		justify-content: flex-start;
	}
	.song-info[data-pos='right'] .lyrics-loader {
		justify-content: flex-end;
	}
	.loader-card {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: clamp(16px, 0.833vw, 21px);
		min-width: 0;
	}
	.song-info[data-pos='left'] .loader-card {
		justify-content: flex-start;
	}
	.song-info[data-pos='right'] .loader-card {
		flex-direction: row-reverse;
		justify-content: flex-start;
	}
	/* the loader follows the lyrics' text background; padding keeps the
	   spinner and text off the box edges */
	:global(.window[data-bg='solid']) .loader-card {
		padding: 0.35em 0.55em;
		border-radius: 0.15em;
		background: var(--text-bg);
	}
	:global(.window[data-bg='half']) .loader-card {
		padding: 0.35em 0.55em;
		border-radius: 0.15em;
		background: color-mix(in srgb, var(--text-bg) 52%, transparent);
	}
	/* the lyric-change indicator: a minimal circular spinner */
	.loader-cover {
		flex: none;
		width: var(--dock-h);
		height: var(--dock-h);
		border-radius: 50%;
		border: 1.5px solid color-mix(in srgb, var(--ink) 22%, transparent);
		border-top-color: var(--ink);
		animation: spin 0.9s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.cards,
		.lyrics-loader,
		.lyrics-loader[data-visible='true'] {
			transition: none;
		}
		.loader-cover {
			animation: none;
		}
	}
</style>
