fetch('https://worker.test/read').catch(() => {}); fetch('https://worker.test/send', {method: 'POST', body: 'x', mode: 'no-cors'}).catch(() => {});
