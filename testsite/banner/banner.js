// A handmade cookie banner no rule knows.
const load = (host) => { new Image().src = `https://${host}/image.gif?${Math.random()}`; };
const choice = localStorage.choice;
const track = (value) => load(value === "yes" ? "only-after-yes.test" : "despite-no.test"); // the latter is a violation
const decide = (value) => {
    localStorage.choice = value;
    document.getElementById("banner")?.remove();
    track(value);
    if (value === "yes") document.cookie = "_fbp=fb.1; max-age=7776000; path=/";
    load(`once-${value}.test`); // only at the moment of the click
};
if (choice) track(choice);
else setTimeout(() => {
    document.body.insertAdjacentHTML("beforeend", `<div id="banner" role="dialog" style="position:fixed;bottom:0;left:0;width:100%;height:200px;background:#fff;z-index:999">
        <p>We use cookies and similar technologies to improve our website. Read more in our privacy policy.</p>
        <button id="yes">Accept all</button> <button id="no">Reject all</button></div>`);
    document.getElementById("yes").onclick = (event) => event.isTrusted && decide("yes"); // real clicks only
    document.getElementById("no").onclick = () => decide("no");
}, 1500);
