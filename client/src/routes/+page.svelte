<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { fade } from 'svelte/transition';
	import { prefersReducedMotion } from 'svelte/motion';
	import AmbientBg from '#lib/ambient-bg.svelte';
	import DebugPanel from '#lib/DebugPanel.svelte';
	import SongInfo from '#lib/SongInfo.svelte';
	import LyricControl from '#lyrics/LyricControl.svelte';
	import LyricDeck from '#lib/LyricDeck.svelte';
	import { server } from '#lib/connection.svelte.ts';
	import { isTauriWebview } from '#lib/platform.ts';
	import { FONT_FAMILY_CSS, FONT_FAMILY_TRACKING, FONT_WEIGHTS, settings } from '#lyrics/settings.svelte.ts';
	import { themeColors } from '#lyrics/theme.svelte.ts';
	import { attachWheelResize } from '#lyrics/wheel.ts';

	// The overlay inside the Tauri wrapper is transparent over the desktop: the
	// ambient background is browser-only decoration there. Set after mount so
	// hydration matches the prerendered page.
	let embedded = $state(false);
	// The wrapper holds Alt+Shift+F to hand the mouse back; while held it also
	// asks the page to force the lyric controls open (see the hook in onMount).
	// Two independent sources, so neither a missed keyup nor a stale wrapper
	// event can leave the controls stuck open or shut.
	let holdFromWrapper = $state(false);
	let holdFromKeys = $state(false);
	// True only while the tray menu's Lyric Control latch is on (not while
	// Alt+Shift+F is merely held): shows the top-right close button.
	let lyricControlLatched = $state(false);
	const holdControls = $derived(holdFromWrapper || holdFromKeys);

	type TauriInvoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;
	const tauriInvoke = (command: string, args?: Record<string, unknown>) => {
		const w = window as Window & {
			__TAURI_INTERNALS__?: { invoke?: TauriInvoke };
			__TAURI__?: { core?: { invoke?: TauriInvoke } };
		};
		const invoke = w.__TAURI_INTERNALS__?.invoke ?? w.__TAURI__?.core?.invoke;
		if (!invoke) return Promise.resolve();
		try {
			return invoke(command, args).catch(() => {});
		} catch {
			return Promise.resolve();
		}
	};

	const closeLyricControl = () => {
		lyricControlLatched = false;
		holdFromWrapper = false;
		void tauriInvoke('close_lyric_control');
	};
	const quitApp = () => {
		void tauriInvoke('quit_app');
	};

	// 5-second startup tip inside SongInfo on page load, ONLY when no media is
	// currently playing on SMTC. Picks a random tip different from the previous load.
	const INTRO_MS = 5000;
	const INTRO_PROBE_MS = 500;
	const LAST_TIP_KEY = 'floatingLyricsLastTip';
	const INTRO_TIPS: readonly { title: string; artist: string; album: string }[] = [
		{ title: 'Lyric too small? change font size by scrolling!', artist: 'Tips', album: 'press Alt+Shift+F' },
		{ title: 'You can change lyric width from lyric control!', artist: 'Tips', album: 'press Alt+Shift+F' },
		{ title: 'You can toggle lyric controls from tray menu!', artist: 'Tips', album: 'check Tray Menu' },
		{ title: 'Save some CPU usage by disabling Blur & Glow Effect', artist: 'Tips', album: 'check Tray Menu' },
		{ title: 'You can customize lyric display to match your preference!', artist: 'Tips', album: 'press Alt+Shift+F' },
		{ title: 'Lyrics not correct?, you can change it!', artist: 'Tips', album: 'check Tray Menu' },
		{ title: 'Dont like the karaoke lines? you can disable it!', artist: 'Tips', album: 'check Tray Menu' }
	];
	function pickRandomTip(): { title: string; artist: string; album: string } {
		let last = -1;
		try {
			const stored = Number(localStorage.getItem(LAST_TIP_KEY));
			if (Number.isInteger(stored)) last = stored;
		} catch {}
		const choices = INTRO_TIPS.map((_, i) => i).filter((i) => i !== last);
		const pool = choices.length ? choices : [0];
		const chosen = pool[Math.floor(Math.random() * pool.length)];
		try {
			localStorage.setItem(LAST_TIP_KEY, String(chosen));
		} catch {}
		return INTRO_TIPS[chosen];
	}
	let introTip = $state<{ title: string; artist: string; album: string }>(INTRO_TIPS[0]);
	let introPhase = $state<'pending' | 'showing' | 'done'>(settings.disableIntro ? 'done' : 'pending');
	let introProbeTimedOut = $state(false);
	const introActive = $derived(introPhase === 'showing');

	// Manual pause (tray toggle / console helpers) is kept strictly separate from
	// playback-driven hiding so pausing/resuming a song never leaves the tray
	// toggle stuck or fights user intent.
	let manualHidden = $state(false);
	let initialWaitTimedOut = $state(false);

	const hideLyrics = () => {
		manualHidden = true;
	};
	const showLyrics = () => {
		manualHidden = false;
	};
	const toggleLyrics = () => {
		manualHidden = !manualHidden;
		return manualHidden;
	};

	onMount(() => {
		embedded = isTauriWebview();
		document.documentElement.classList.toggle('embedded', embedded);
		introTip = pickRandomTip();
		const introProbeTimer = setTimeout(() => {
			introProbeTimedOut = true;
		}, INTRO_PROBE_MS);

		// Console controls hide the complete page body without unmounting Svelte.
		const body = document.body;
		const consoleWindow = window as Window & {
			hideLyrics?: () => void;
			showLyrics?: () => void;
			toggleLyrics?: () => boolean;
			__isLyricsManuallyPaused?: () => boolean;
			nextLyricsCandidate?: () => Promise<void>;
			__floatingLyricsHold?: (held: boolean, latched?: boolean) => void;
			__floatingLyricsCandidatePending?: (pending: boolean) => void;
		};
		consoleWindow.hideLyrics = hideLyrics;
		consoleWindow.showLyrics = showLyrics;
		consoleWindow.toggleLyrics = toggleLyrics;
		consoleWindow.__isLyricsManuallyPaused = () => manualHidden;
		// Switches to the next alternative lyrics version (same as the control bar button).
		consoleWindow.nextLyricsCandidate = () => server.nextCandidate();
		// The wrapper's tray action changes the candidate itself: it marks the
		// switch here so the song-info loader shows, like for a page-side one.
		consoleWindow.__floatingLyricsCandidatePending = (pending) =>
			server.markCandidatePending(pending);
		consoleWindow.__floatingLyricsHold = (held, latched = false) => {
			holdFromWrapper = held;
			lyricControlLatched = held && latched;
			// The wrapper polls the real key state, so its release is
			// authoritative: drop the page's own hold with it.
			if (!held) holdFromKeys = false;
		};

		// DevTools visual controls. These are runtime-only and do not touch saved settings.
		const root = document.documentElement;
		const toggleBlur = (force?: boolean) => {
			const disabled = force ?? !root.classList.contains('dev-no-blur');
			root.classList.toggle('dev-no-blur', disabled);
			console.log(`Blur: ${disabled ? 'OFF' : 'ON'}`);
			return disabled;
		};
		const toggleFancy = (force?: boolean) => {
			const disabled = force ?? !root.classList.contains('dev-no-fancy');
			root.classList.toggle('dev-no-fancy', disabled);
			console.log(`Glow effect: ${disabled ? 'OFF' : 'ON'}`);
			return disabled;
		};
		const toggleWordSync = (force?: boolean) => {
			settings.karaoke = force ?? !settings.karaoke;
			console.log(`Word sync: ${settings.karaoke ? 'ON' : 'OFF'}`);
			return settings.karaoke;
		};
		const toggleAlbumName = (force?: boolean) => {
			settings.showAlbum = force ?? !settings.showAlbum;
			console.log(`Show album name: ${settings.showAlbum ? 'ON' : 'OFF'}`);
			return settings.showAlbum;
		};
		const toggleDisableIntro = (force?: boolean) => {
			settings.disableIntro = force ?? !settings.disableIntro;
			if (settings.disableIntro && introPhase !== 'done') {
				introPhase = 'done';
			}
			const w = window as Window & { __FLOATING_LYRICS_DISABLE_INTRO__?: unknown };
			if (w.__FLOATING_LYRICS_DISABLE_INTRO__ !== settings.disableIntro) {
				w.__FLOATING_LYRICS_DISABLE_INTRO__ = settings.disableIntro;
				void tauriInvoke('set_disable_tips_intro', { disabled: settings.disableIntro });
			}
			console.log(`Disable tips intro: ${settings.disableIntro ? 'ON' : 'OFF'}`);
			return settings.disableIntro;
		};
		const consoleVisuals = window as Window & {
			toggleBlur?: typeof toggleBlur;
			toggleFancy?: typeof toggleFancy;
			toggleGlow?: typeof toggleFancy;
			toggleWordSync?: typeof toggleWordSync;
			__isWordSyncEnabled?: () => boolean;
			toggleAlbumName?: typeof toggleAlbumName;
			__isAlbumNameEnabled?: () => boolean;
			toggleDisableIntro?: typeof toggleDisableIntro;
			__isIntroDisabled?: () => boolean;
		};
		consoleVisuals.toggleBlur = toggleBlur;
		consoleVisuals.toggleFancy = toggleFancy;
		consoleVisuals.toggleGlow = toggleFancy;
		consoleVisuals.toggleWordSync = toggleWordSync;
		consoleVisuals.__isWordSyncEnabled = () => settings.karaoke;
		consoleVisuals.toggleAlbumName = toggleAlbumName;
		consoleVisuals.__isAlbumNameEnabled = () => settings.showAlbum;
		consoleVisuals.toggleDisableIntro = toggleDisableIntro;
		consoleVisuals.__isIntroDisabled = () => settings.disableIntro;

		// Alt+Shift+F is the wrapper's "hand the mouse back" hold: keep the
		// controls open while it is held. The wrapper polls the same combo (it
		// also breaks click-through) and mirrors it through the hook above;
		// these listeners cover the page running on its own.
		const pressed = new Set<string>();
		const holdCombo = () =>
			pressed.has('KeyF') &&
			(pressed.has('AltLeft') || pressed.has('AltRight')) &&
			(pressed.has('ShiftLeft') || pressed.has('ShiftRight')) &&
			!pressed.has('ControlLeft') &&
			!pressed.has('ControlRight') &&
			!pressed.has('MetaLeft') &&
			!pressed.has('MetaRight');
		// The event's own modifier state is authoritative: Alt combos can
		// swallow a keyup, and a stale entry would keep the hold on forever.
		const track = (event: KeyboardEvent, down: boolean) => {
			if (down) pressed.add(event.code);
			else pressed.delete(event.code);
			if (!event.altKey) { pressed.delete('AltLeft'); pressed.delete('AltRight'); }
			if (!event.shiftKey) { pressed.delete('ShiftLeft'); pressed.delete('ShiftRight'); }
			if (!event.ctrlKey) { pressed.delete('ControlLeft'); pressed.delete('ControlRight'); }
			if (!event.metaKey) { pressed.delete('MetaLeft'); pressed.delete('MetaRight'); }
		};
		const onKeyDown = (event: KeyboardEvent) => {
			track(event, true);
			const editable =
				event.target instanceof Element &&
				!!event.target.closest('input, textarea, select, [contenteditable="true"]');
			if (editable || !holdCombo()) return;
			event.preventDefault();
			holdFromKeys = true;
		};
		const onKeyUp = (event: KeyboardEvent) => {
			track(event, false);
			if (!holdCombo()) holdFromKeys = false;
		};
		const clearHold = () => {
			pressed.clear();
			holdFromKeys = false;
		};
		const onVisibilityChange = () => {
			if (document.hidden) clearHold();
		};
		document.addEventListener('keydown', onKeyDown, true);
		document.addEventListener('keyup', onKeyUp, true);
		document.addEventListener('visibilitychange', onVisibilityChange);
		window.addEventListener('blur', clearHold);

		const disconnectServer = server.connect();
		// A server that neither answers nor refuses must not leave the page hidden for good.
		const unreachable = setTimeout(() => {
			if (server.status === 'connecting') initialWaitTimedOut = true;
		}, 4000);
		// Wheel resizes the text instead of scrolling: 4px steps, kept inside the
		// limits the current lyric width allows (see lyric-limits.ts). Wheel down = smaller.
		const detachWheel = attachWheelResize({
			// let the debug panel scroll
			shouldIgnore: (e) => e.target instanceof Element && !!e.target.closest('[data-debug]'),
			onStep: (steps) => settings.stepFont(-steps)
		});
		return () => {
			document.documentElement.classList.remove('embedded');
			body.classList.remove('lyrics-window-hidden');
			if (consoleWindow.hideLyrics === hideLyrics) delete consoleWindow.hideLyrics;
			if (consoleWindow.showLyrics === showLyrics) delete consoleWindow.showLyrics;
			if (consoleWindow.toggleLyrics === toggleLyrics) delete consoleWindow.toggleLyrics;
			delete consoleWindow.__isLyricsManuallyPaused;
			delete consoleWindow.nextLyricsCandidate;
			delete consoleWindow.__floatingLyricsCandidatePending;
			delete consoleWindow.__floatingLyricsHold;
			holdFromWrapper = false;
			holdFromKeys = false;
			lyricControlLatched = false;
			document.removeEventListener('keydown', onKeyDown, true);
			document.removeEventListener('keyup', onKeyUp, true);
			document.removeEventListener('visibilitychange', onVisibilityChange);
			window.removeEventListener('blur', clearHold);
			if (consoleVisuals.toggleBlur === toggleBlur) delete consoleVisuals.toggleBlur;
			if (consoleVisuals.toggleFancy === toggleFancy) delete consoleVisuals.toggleFancy;
			if (consoleVisuals.toggleGlow === toggleFancy) delete consoleVisuals.toggleGlow;
			if (consoleVisuals.toggleWordSync === toggleWordSync) delete consoleVisuals.toggleWordSync;
			delete consoleVisuals.__isWordSyncEnabled;
			if (consoleVisuals.toggleAlbumName === toggleAlbumName) delete consoleVisuals.toggleAlbumName;
			delete consoleVisuals.__isAlbumNameEnabled;
			if (consoleVisuals.toggleDisableIntro === toggleDisableIntro) delete consoleVisuals.toggleDisableIntro;
			delete consoleVisuals.__isIntroDisabled;
			root.classList.remove('dev-no-blur', 'dev-no-fancy');
			detachWheel();
			clearTimeout(introProbeTimer);
			clearTimeout(unreachable);
			disconnectServer();
		};
	});

	// Decide once on page load whether to show the startup tip:
	// - If media is already playing on SMTC, skip the tip completely.
	// - If the server greeting arrives (or connection fails/times out) with no
	//   media playing, show the random tip for INTRO_MS, and dismiss it early if
	//   media starts playing in the meantime.
	$effect(() => {
		if (settings.disableIntro) {
			if (introPhase !== 'done') introPhase = 'done';
			return;
		}
		const playingNow = server.playbackKnown && !server.paused;
		if (introPhase === 'pending') {
			if (playingNow) {
				introPhase = 'done';
				return;
			}
			const noMediaKnown =
				(server.playbackKnown && server.paused) ||
				server.greetingReceived ||
				server.status === 'closed' ||
				introProbeTimedOut;
			if (noMediaKnown) {
				introPhase = 'showing';
			}
		} else if (introPhase === 'showing' && playingNow) {
			introPhase = 'done';
		}
	});
	$effect(() => {
		if (introPhase !== 'showing') return;
		const timer = setTimeout(() => {
			introPhase = 'done';
		}, INTRO_MS);
		return () => clearTimeout(timer);
	});

	const lines = $derived(server.lines);
	const active = $derived(Math.min(server.active, lines.length - 1));
	const playing = $derived(!server.paused);

	// Effective page visibility combines manual tray pause with live playback
	// state. Pausing hides immediately with no artificial delay, and resuming
	// reveals immediately so playing songs can never stay stuck hidden.
	const playbackHidden = $derived(
		server.status === 'open' && server.playbackKnown
			? server.paused
			: server.status === 'closed'
				? false
				: !initialWaitTimedOut
	);
	const windowHidden = $derived(
		!holdControls && introPhase === 'done' && (manualHidden || playbackHidden)
	);

	$effect(() => {
		document.body.classList.toggle('lyrics-window-hidden', windowHidden);
	});

	// Mirror only manual pause state into the tray's "Pause Lyrics" checkmark,
	// so automatic playback pauses never falsely check the tray toggle.
	$effect(() => {
		void tauriInvoke('set_lyrics_window_hidden', { hidden: manualHidden });
	});

	// Automatically enable "Disable hide on hover" when lyric width exceeds 50%,
	// and turn it off when width drops below 50%.
	let lastWideHover: boolean | null = null;
	$effect(() => {
		const w = settings.width;
		const wide = w > 50;
		if (lastWideHover === null) {
			lastWideHover = wide;
			if (wide) void tauriInvoke('set_disable_hover_hide', { disabled: true });
			return;
		}
		if (wide !== lastWideHover) {
			lastWideHover = wide;
			void tauriInvoke('set_disable_hover_hide', { disabled: wide });
		}
	});
	const DECK_OUT_MS = 380; // a replaced song's lyrics fade out over this long
	const showRoma = $derived(
		settings.romanizationMode === 'both' || settings.romanizationMode === 'romanized'
	);
	const showTr = $derived(
		settings.romanizationMode === 'both' || settings.romanizationMode === 'translated'
	);
	const colors = $derived(themeColors(settings.colorTheme, server.coverSeed));
	const weight = $derived(FONT_WEIGHTS[settings.fontWeightPreset]);
	const fontCssFamily = $derived(FONT_FAMILY_CSS[settings.fontFamily]);
	const fontTracking = $derived(FONT_FAMILY_TRACKING[settings.fontFamily]);
	// The controls and the song info share one slot at the bottom: while the
	// controls are up, the song info steps aside.
	let controlsOpen = $state(false);
	// true once the intro has finished and the card holds the current song: the lyrics wait for that
	const songInfoReady = $derived(!introActive && server.presented.songId === server.songId);

	const desktop = new MediaQuery('min-width: 768px');

	const hasSubs = $derived(lines.some((line) => line.roma || line.tr));

	// Persist settings, debounced: zoom and width change rapidly.
	$effect(() => {
		settings.romanizationMode;
		settings.fontWeightPreset;
		settings.fontFamily;
		settings.backgroundPreset;
		settings.position;
		settings.verticalPosition;
		settings.colorTheme;
		settings.width;
		settings.fontSize;
		settings.karaoke;
		settings.showAlbum;
		settings.disableIntro;
		settings.lyricMode;
		settings.lyricAnimation;
		untrack(() => settings.scheduleSave());
	});
</script>

<svelte:head><title>Floating Lyrics</title></svelte:head>

{#if !embedded}
	<AmbientBg color={colors.bg} accent={colors.ink} />
{/if}

<div
	class="window"
	data-pos={settings.position}
	data-vpos={settings.verticalPosition}
	data-bg={settings.backgroundPreset}
	data-controls-open={controlsOpen || holdControls}
	style:--z={settings.zoom}
	style:--lyric-font={fontCssFamily}
	style:--lyric-tracking={fontTracking}
	style:--line-weight={weight.main}
	style:--line-translation-weight={weight.translation}
	style:--ink={colors.ink}
	style:--ink-bright={colors.bright}
	style:--text-bg={colors.bg}
>
	<DebugPanel />

	<!-- keyed by song id: changing songs immediately fades out the old song's
	     lyrics while the new deck prepares and enters with the settled card. -->
	{#each [server.songId] as id (id)}
		<div
			class="deck"
			out:fade={{ duration: prefersReducedMotion.current ? 0 : DECK_OUT_MS }}
		>
			<LyricDeck
				live={id === server.songId}
				hidden={windowHidden}
				songInfoReady={songInfoReady}
				positionReady={server.positionSettled}
				desktop={desktop.current}
				{lines}
				{active}
				{playing}
				{showRoma}
				{showTr}
				karaoke={settings.karaoke}
				lyricAnimation={settings.lyricAnimation}
				lyricMode={settings.lyricMode}
				elapsed={server.elapsed}
				zoom={settings.zoom}
				place={settings.position}
				vpos={settings.verticalPosition}
				width={settings.width}
			/>
		</div>
	{/each}

		<SongInfo
			place={settings.position}
			vpos={settings.verticalPosition}
			away={controlsOpen}
			showAlbum={settings.showAlbum}
			intro={introActive ? introTip : null}
		/>

		<LyricControl
			bind:visible={controlsOpen}
			forceVisible={holdControls}
			showClose={lyricControlLatched}
			{closeLyricControl}
			showQuitApp={embedded}
			{quitApp}
			{hasSubs}
			onFontStep={(steps) => settings.stepFont(steps)}
			bind:lyricAnimation={settings.lyricAnimation}
			bind:lyricMode={settings.lyricMode}
			bind:romanizationMode={settings.romanizationMode}
			bind:fontWeightPreset={settings.fontWeightPreset}
			bind:fontFamily={settings.fontFamily}
			bind:backgroundPreset={settings.backgroundPreset}
			bind:place={settings.position}
			bind:vpos={settings.verticalPosition}
			bind:colorTheme={settings.colorTheme}
			bind:width={settings.width}
		/>
</div>
