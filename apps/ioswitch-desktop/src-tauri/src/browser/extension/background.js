// WebRTC 只能走代理，不直接发 UDP
chrome.privacy.network.webRTCIPHandlingPolicy.set({ value: "disable_non_proxied_udp" });
