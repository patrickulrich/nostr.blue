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
            const hadController = Boolean(navigator.serviceWorker.controller);
            navigator.serviceWorker.register('/sw.js')
                .then(reg => {
                    console.log('[PWA] Service Worker registered:', reg.scope);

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
                                    // Dispatch custom event for the app to handle
                                    window.dispatchEvent(new CustomEvent('sw-update-available'));
                                }
                            });
                        }
                    });
                })
                .catch(err => console.error('[PWA] Service Worker registration failed:', err));

            // Reload only when an existing controller is replaced by an updated SW
            // (never on first visit when controller transitions from null -> active).
            let reloading = false;
            navigator.serviceWorker.addEventListener('controllerchange', () => {
                if (!hadController || reloading) return;
                reloading = true;
                console.log('[PWA] Controller changed, reloading for update...');
                window.location.reload();
            });
        });
    }
}
