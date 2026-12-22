fetch('https://shared.test/read').catch(() => {}); fetch('https://shared.test/send', {method: 'POST', body: 'x', mode: 'no-cors'}).catch(() => {});
