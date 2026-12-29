import { version } from '$app/env';
import { assets, immutable, prerendered } from '$app/manifest';
import { self } from '$app/service-worker';

const CACHE = `app-${version}`;
const FONTS = 'fonts';
// manifest paths are relative to the base path, which is where this worker is served from
const FILES = [...immutable, ...assets, ...prerendered].map((f) => new URL(`./${f.path.replace(/^\//, '')}`, location.href).pathname);

self.addEventListener('install', (event) => {
	event.waitUntil(
		caches
			.open(CACHE)
			.then((cache) => cache.addAll(FILES))
			.then(() => self.skipWaiting())
	);
});

self.addEventListener('activate', (event) => {
	event.waitUntil(
		caches
			.keys()
			.then((keys) => Promise.all(keys.filter((k) => k !== CACHE && k !== FONTS).map((k) => caches.delete(k))))
			.then(() => self.clients.claim())
	);
});

self.addEventListener('fetch', (event) => {
	if (event.request.method !== 'GET') return;
	const url = new URL(event.request.url);
	const font = url.hostname === 'fonts.googleapis.com' || url.hostname === 'fonts.gstatic.com';
	if (!font && url.origin !== location.origin) return;

	event.respondWith(
		(async () => {
			const cache = await caches.open(font ? FONTS : CACHE);
			const hit = await cache.match(event.request);
			if (hit) return hit;
			const response = await fetch(event.request);
			if (font && response.ok) cache.put(event.request, response.clone());
			return response;
		})()
	);
});
