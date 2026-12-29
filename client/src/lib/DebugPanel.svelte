<script lang="ts">
	import { onMount } from 'svelte';
	import { server } from './connection.svelte.ts';
	import { settings } from '#lyrics/settings.svelte.ts';
	import { readStoredJson, writeStoredJson } from '#lyrics/storage';

	const KEY = 'lyricScrollerDebug';
	const PILL_KEY = 'lyricScrollerDebugPillVisible';
	let open = $state(readStoredJson(KEY) === true);
	let pillVisible = $state(readStoredJson(PILL_KEY) === true);
	let now = $state(Date.now());
	let copied = $state('Copy report');

	function toggle() {
		open = !open;
		writeStoredJson(KEY, open);
	}
	function keydown(e: KeyboardEvent) {
		if (e.key.toLowerCase() === 'd' && !e.ctrlKey && !e.metaKey && !e.altKey && !e.repeat) toggle();
	}
	onMount(() => {
		const timer = setInterval(() => (now = Date.now()), 500);
		// Expose a small developer-console switch so the status pill can be hidden
		// without removing access to the debug panel permanently.
		window.setDebugPillVisible = (visible?: boolean) => {
			pillVisible = visible ?? !pillVisible;
			writeStoredJson(PILL_KEY, pillVisible);
			return pillVisible;
		};
		return () => {
			clearInterval(timer);
			delete window.setDebugPillVisible;
		};
	});

	const ms = (value: number | null | undefined) => (value == null ? '-' : `${Math.round(value)} ms`);
	const clock = (s: number) =>
		`${Math.floor(s / 60)}:${(s % 60).toFixed(2).padStart(5, '0')}`;
	const line = $derived(`${server.active + 1}/${server.lines.length}`);
	const info = $derived(server.fetchInfo);
	// One compact word for where the lyrics came from: cache, network, push or a fetch in flight.
	const source = $derived.by(() => {
		const i = server.fetchInfo;
		if (i.state === 'pending') return 'fetching';
		if (i.state === 'failed') return 'failed';
		const kind = i.state === 'pushed' ? 'push' : i.cached === true ? 'cache' : i.cached === false ? 'net' : '';
		const label = [kind, i.provider].filter(Boolean).join(' ');
		return label && i.cached === false && i.ms != null ? `${label} ${i.ms}ms` : label;
	});
	const candidate = $derived(
		info.totalCandidates != null
			? `${Math.min((info.candidateOffset ?? 0) + 1, info.totalCandidates)}/${info.totalCandidates} · cycle ${info.cycle}`
			: ''
	);

	// read from the page itself, refreshed with the 500 ms clock
	const fontSize = $derived.by(() => {
		void now;
		if (typeof document === 'undefined') return '-';
		const el = document.querySelectorAll('.lyric-container .line')[Math.max(0, server.active)]?.querySelector('.text');
		const zoom = settings.zoom;
		return el && zoom ? `${Math.round(parseFloat(getComputedStyle(el).fontSize))}px` : '-';
	});

	const find = (selector: string) => document.querySelector<HTMLElement>(selector);
	const box = (selector: string) => {
		const el = find(selector);
		return el ? `${el.offsetWidth} × ${el.offsetHeight} px` : '-';
	};
	const font = (el: Element | null | undefined) =>
		el ? `${+parseFloat(getComputedStyle(el).fontSize).toFixed(1)} px` : '-';
	const style = (selector: string, property: string) => {
		const el = find(selector);
		return el ? getComputedStyle(el).getPropertyValue(property) : '-';
	};
	// every size on screen, measured from the page
	function sizes(): [string, string | number][] {
		if (typeof document === 'undefined') return [];
		const row = document.querySelectorAll('.lyric-container .line')[Math.max(0, server.active)];
		return [
			['viewport', `${innerWidth} × ${innerHeight} px @${devicePixelRatio}x`],
			['window padding', style('.window', 'padding-left')],
			['row gap', style('.window', 'row-gap')],
			['width setting', `${Math.round(settings.width)}%`],
			['lyric container', box('.lyric-container')],
			['width guide', box('.width-guide')],
			['font size (chosen)', `${+settings.fontSize.toFixed(1)} px`],
			['font size (allowed)', `${+settings.fontBounds.min.toFixed(1)} – ${+settings.fontBounds.max.toFixed(1)} px`],
			['font size (drawn)', `${+settings.effectiveFontSize.toFixed(1)} px, zoom ${+settings.zoom.toFixed(3)}x`],
			['line font', font(row)],
			['lyric text', font(row?.querySelector('.text'))],
			['romaji / translation', font(row?.querySelector('.sub'))],
			['line spacing', style('.lyric-container .line', 'margin-bottom')],
			['song info', box('.song-info')],
			['album cover', box('.album-cover')],
			['title font', font(find('.song-info .title'))],
			['artist font', font(find('.song-info .artist'))],
			['control bar', box('.lyric-control')],
			['control button', box('.ctl-item')]
		];
	}
	const lyricWidth = $derived.by(() => {
		void now;
		void settings.width;
		const el = typeof document === 'undefined' ? null : find('.lyric-container');
		return el ? `${el.offsetWidth}px` : '-';
	});

	const groups = $derived.by(() => {
		if (!open) return [];
		void now; // keep the sizes live
		const d = server.debug;
		const song = server.song;
		const current = server.lines[server.active];
		const next = server.lines[server.active + 1];
		const cover = server.coverSrc;
		return [
			['Connection', [
				['status', server.status],
				['url', d.url],
				['retries', d.retries],
				['messages', d.messages],
				['last message', d.lastAt ? `${d.lastType}, ${ms(Math.max(0, now - d.lastAt))} ago` : '-']
			]],
			['Song', [
				['title', song?.title || '-'],
				['artist', song?.artist || '-'],
				['album', song?.album || '-'],
				['videoId', song?.videoId || '-'],
				['music eligible', String(song?.isMusicEligible ?? '-')],
				['cover', !cover ? 'none' : cover.startsWith('data:') ? 'data URL' : 'proxied']
			]],
			['Playback', [
				['state', server.paused ? 'paused' : 'playing'],
				['time', `${clock(server.elapsed)} / ${clock(server.duration)}`],
				['drift', ms(d.driftMs)],
				['sample age', ms(d.sampleAgeMs)]
			]],
			['Lyrics', [
				['state', server.lyricsState],
				['request', d.fetch],
				['fetch state', info.state],
				['source', source || '-'],
				['cached', info.cached == null ? '-' : String(info.cached)],
				['retry', `${info.retry}/${info.retryMax}`],
				['candidate', info.totalCandidates == null ? '-' : `${(info.candidateOffset ?? 0) + 1}/${info.totalCandidates}`],
				['cycle', info.cycle],
				['matched', info.matchedCandidate || '-'],
				['line', line],
				['line start', current ? clock(current.t / 1000) : '-'],
				['next line in', next ? ms(next.t - server.elapsed * 1000) : '-']
			]],
			['Sizes', sizes()],
			['Display', [
				['layout', `${settings.position}/${settings.verticalPosition}, ${Math.round(settings.width)}%, ${+settings.effectiveFontSize.toFixed(1)}px`],
				['theme', `${settings.colorTheme}, cover seed ${server.coverSeed?.toString(16) ?? '-'}`],
				['style', `${settings.fontWeightPreset}, bg ${settings.backgroundPreset}, romaji ${settings.romanizationMode}`]
			]]
		] as [string, [string, string | number][]][];
	});

	async function copy() {
		try {
			await navigator.clipboard.writeText(JSON.stringify({ groups, log: server.debug.log }, null, 2));
			copied = 'Copied';
		} catch {
			copied = 'Copy blocked, select the text';
		}
		setTimeout(() => (copied = 'Copy report'), 2000);
	}
</script>

<svelte:window onkeydown={keydown} />

<div class="debug" data-debug data-status={server.status}>
	{#if pillVisible}
		<button class="pill" type="button" onclick={toggle} aria-expanded={open} title="Debug info (D)">
			<span class="dot" aria-hidden="true"></span>
			{server.status} · lyrics {server.lyricsState}{source ? ` (${source})` : ''}{candidate ? ` · cand ${candidate}` : ''}{info.retry ? ` · retry ${info.retry}/${info.retryMax}` : ''} · line {line} · width {Math.round(settings.width)}% ({lyricWidth}) · font {fontSize}
		</button>
	{/if}
	{#if open}
		<div class="panel">
			{#each groups as [name, rows] (name)}
				<h2>{name}</h2>
				<dl>
					{#each rows as [label, value] (label)}
						<dt>{label}</dt>
						<dd>{value}</dd>
					{/each}
				</dl>
			{/each}
			<h2>Events</h2>
			{#each server.debug.log as entry, i (i)}
				<p>{entry}</p>
			{/each}
			<button class="pill" type="button" onclick={copy}>{copied}</button>
		</div>
	{/if}
</div>

<style>
	.debug {
		position: absolute;
		top: 14px;
		left: 16px;
		z-index: 30;
		max-width: calc(100% - 32px);
		color: rgba(255, 255, 255, 0.78);
		font-size: 11px;
		font-weight: 500;
		font-variant-numeric: tabular-nums;
	}
	.pill {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px;
		padding: 4px 10px;
		border: 1px solid rgba(255, 255, 255, 0.1);
		border-radius: 999px;
		background: rgba(18, 18, 18, 0.9);
		color: inherit;
		font: inherit;
		cursor: pointer;
	}
	.dot {
		width: 7px;
		height: 7px;
		border-radius: 50%;
		background: #e06a6a;
	}
	[data-status='open'] .dot {
		background: #6fd38b;
	}
	[data-status='connecting'] .dot {
		background: #e0b45c;
	}
	.panel {
		width: 340px;
		max-width: 100%;
		max-height: calc(100dvh - 60px);
		margin-top: 6px;
		padding: 10px 12px;
		overflow: auto;
		overflow-wrap: anywhere;
		border: 1px solid rgba(255, 255, 255, 0.12);
		border-radius: 10px;
		background: rgba(12, 12, 12, 0.96);
		user-select: text;
		-webkit-user-select: text;
	}
	h2 {
		margin: 8px 0 3px;
		color: #fff;
		font-size: 11px;
		font-weight: 700;
	}
	dl {
		display: grid;
		grid-template-columns: 88px minmax(0, 1fr);
		gap: 2px 8px;
	}
	dt {
		color: rgba(255, 255, 255, 0.5);
	}
	.panel .pill {
		margin-top: 10px;
	}
	.panel {
		max-height: calc(100dvh - 80px);
		overflow-y: auto;
	}
</style>
