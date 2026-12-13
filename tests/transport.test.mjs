import { connect } from "node:net";
import assert from "node:assert/strict";
import { test } from "node:test";

function exchange(data) {
  return new Promise((resolve, reject) => {
    const socket = connect(18109, "127.0.0.1", () => socket.write(data));
    let text = "";
    socket.setTimeout(4000, () => socket.destroy(new Error("socket deadline missed")));
    socket.on("data", chunk => text += chunk);
    socket.on("error", reject);
    socket.on("end", () => resolve(text));
  });
}

test("an incomplete header cannot occupy a connection past the header deadline", async () => {
  const response = await exchange("POST / HTTP/1.1\r\nHost: localhost\r\n");
  assert.ok(response === "" || response.startsWith("HTTP/1.1 408"));
});

test("duplicate authorization headers are rejected", async () => {
  const response = await exchange([
    "POST / HTTP/1.1", "Host: localhost", "Connection: close",
    "Authorization: Bearer " + process.env.SRH_TOKEN, "Authorization: Bearer invalid",
    "Content-Length: 8", "", '["PING"]',
  ].join("\r\n"));
  assert.match(response, /^HTTP\/1\.1 401 /);
  assert.ok(!response.includes(process.env.SRH_TOKEN));
});
