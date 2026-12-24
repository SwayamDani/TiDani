// A browser's socket refused so the browser can tell why: opened, then closed at once with a
// SOCKET_REFUSED code and the reason. A 403 handshake shows it only a failed connection.
// (control has the same helper for the refusals it makes.)

/** The socket `request` asked for, closed with `code` and `reason`. */
export function refusedSocket(request: Request, code: number, reason: string): Response {
  const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
  server.accept();
  server.close(code, reason);
  // A browser that offered a subprotocol (its token) fails a handshake that doesn't name one back.
  const protocol = request.headers.get("Sec-WebSocket-Protocol")?.split(",")[0]?.trim();
  return new Response(null, { status: 101, webSocket: client, headers: protocol ? { "Sec-WebSocket-Protocol": protocol } : {} });
}
