// A tracker on the website's own domain, loaded by the script of a third party
document.cookie = "_pk_id=1; max-age=33955200; path=/";
fetch("/stats/stats.php?visitor=12345", { method: "POST", body: "page" });
