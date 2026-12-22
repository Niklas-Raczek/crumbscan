// Tells which language and time zone the website sees, and shows a banner in Japanese.
const load = (url) => { new Image().src = url; };
load(`https://locale.test/${navigator.languages.join("+")}/${Intl.DateTimeFormat().resolvedOptions().timeZone}`);
const decide = (value) => { localStorage.decision = value; document.querySelector(".notice")?.remove(); load(`https://${value}.test/image.gif`); };
if (localStorage.decision) load(`https://${localStorage.decision}.test/image.gif`);
else {
    document.body.insertAdjacentHTML("beforeend", `<div class="notice" style="position:fixed;bottom:0;width:100%;background:#fff">
        当サイトではクッキーを使用しています。 <a href="/settings">設定</a> <button id="no">拒否する</button> <button id="yes">すべて同意する</button></div>`);
    document.getElementById("yes").onclick = () => decide("japanese-yes");
    document.getElementById("no").onclick = () => decide("japanese-no");
}
