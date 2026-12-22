fetch('https://service.test/read').catch(() => {}); fetch('https://service.test/send', {method: 'POST', body: 'x', mode: 'no-cors'}).catch(() => {});

// Only the proxy notices this one
new WebSocket("wss://secret.test/ws");
