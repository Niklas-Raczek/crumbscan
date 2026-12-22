const canvas = document.getElementById("c");
canvas.getContext("2d").fillText("x", 1, 1);
canvas.toDataURL();
const gl = document.createElement("canvas").getContext("webgl");
gl?.getParameter(0x9246);
gl?.getParameter(gl.VERSION);
new OfflineAudioContext(1, 44100, 44100).startRendering();
new RTCPeerConnection({ iceServers: [{ urls: "stun:stun.test:3478" }] });
