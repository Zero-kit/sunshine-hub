(() => {
  const page = document.body.dataset.streamPage;
  if (!/^[0-9a-f]{32}$/.test(page || "")) return;
  const protocol = location.protocol === "https:" ? "wss:" : "ws:";
  // Correlate the gateway's transport with this Hub page before its script loads.
  window.WebSocket = new Proxy(window.WebSocket, {
    construct(Socket, args, target) {
      const url = new URL(args[0], location.href);
      if (url.protocol === protocol && url.host === location.host &&
          url.pathname === "/watch/api/host/stream/web_socket") {
        url.searchParams.set("hubPage", page);
        args[0] = url.href;
        const socket = Reflect.construct(Socket, args, target);
        const confirm = ({ data }) => {
          if (typeof data !== "string") return;
          let message;
          try { message = JSON.parse(data); } catch { return; }
          if (!Number.isInteger(message?.Response?.video_codec)) return;
          socket.removeEventListener("message", confirm);
          document.body.dataset.streamConfirmed = "true";
          document.dispatchEvent(new Event("hub-stream-confirmed"));
        };
        socket.addEventListener("message", confirm);
        return socket;
      }
      return Reflect.construct(Socket, args, target);
    },
  });

  const fetchUpstream = window.fetch.bind(window);
  window.fetch = (input, options) => {
    if (typeof input === "string" && options?.method === "POST") {
      const url = new URL(input, location.href);
      if (url.origin === location.origin && url.pathname === "/watch/api/host/stream/webrtc") {
        url.searchParams.set("hubPage", page);
        return fetchUpstream(url, options);
      }
    }
    return fetchUpstream(input, options);
  };
})();
