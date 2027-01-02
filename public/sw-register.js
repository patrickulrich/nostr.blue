// Service Worker Registration with Update Notification
if ('serviceWorker' in navigator) {
    // Never let the service worker control local development: its cache-first
    // asset strategy would serve stale wasm/js across `dx serve` rebuilds.
    const isLocalDev = ['localhost', '127.0.0.1'].includes(location.hostname);
    if (isLocalDev) {
        console.log('[PWA] Skipping service worker registration in local development');
        // Clean up any registration left over from before this guard existed.
        navigator.serviceWorker.getRegistrations().then((regs) => {
            for (const reg of regs) reg.unregister();
        });
    } else {
        window.addEventListener('load', () => {
            let hadController = Boolean(navigator.serviceWorker.controller);
            let activeReg = null;
            let reloading = false;

            const notifyUpdateAvailable = () => {
                window.__nbSwUpdateAvailable = true;
                window.dispatchEvent(new CustomEvent('sw-update-available'));
            };

            // Called by PwaUpdateBanner when the user clicks Refresh.
            // Prompts the waiting Service Worker to take over immediately so
            // `controllerchange` reloads onto the new version.
            window.__nbApplySwUpdate = () => {
                const activate = (reg) => {
                    const waiting = reg && reg.waiting;
                    if (waiting) {
                        hadController = true;
                        waiting.postMessage({ type: 'SKIP_WAITING' });
                        // Fallback in case `controllerchange` does not fire promptly.
                        setTimeout(() => {
                            if (!reloading) {
                                reloading = true;
                                window.location.reload();
                            }
                        }, 3000);
                        return;
                    }
                    if (!reloading) {
                        reloading = true;
                        window.location.reload();
                    }
                };
                if (activeReg) {
                    activate(activeReg);
                } else {
                    navigator.serviceWorker
                        .getRegistration()
                        .then(activate)
                        .catch(() => {
                            if (!reloading) {
                                reloading = true;
                                window.location.reload();
                            }
                        });
                }
            };

            navigator.serviceWorker.register('/sw.js')
                .then(reg => {
                    activeReg = reg;
                    console.log('[PWA] Service Worker registered:', reg.scope);

                    // If a waiting SW is already present (e.g. from an earlier check),
                    // surface the update banner right away.
                    if (reg.waiting && navigator.serviceWorker.controller) {
                        console.log('[PWA] Waiting service worker detected on load');
                        notifyUpdateAvailable();
                    }

                    // Check for updates periodically
                    setInterval(() => {
                        reg.update().catch(err => {
                            console.error('[PWA] Service Worker update check failed:', err);
                        });
                    }, 60 * 60 * 1000); // Check every hour

                    // Listen for update found
                    reg.addEventListener('updatefound', () => {
                        const newWorker = reg.installing;
                        if (newWorker) {
                            newWorker.addEventListener('statechange', () => {
                                // New service worker installed and ready to activate
                                if (newWorker.state === 'installed' && navigator.serviceWorker.controller) {
                                    console.log('[PWA] New version available');
                                    notifyUpdateAvailable();
                                }
                            });
                        }
                    });
                })
                .catch(err => console.error('[PWA] Service Worker registration failed:', err));

            // Reload only when an existing controller is replaced by an updated SW
            // (never on first visit when controller transitions from null -> active).
            // Once the first controller claims the page, flip `hadController = true`
            // so subsequent SW updates during the same first-visit session reload cleanly.
            navigator.serviceWorker.addEventListener('controllerchange', () => {
                if (!hadController) {
                    hadController = true;
                    return;
                }
                if (reloading) return;
                reloading = true;
                console.log('[PWA] Controller changed, reloading for update...');
                window.location.reload();
            });
        });
    }
}
