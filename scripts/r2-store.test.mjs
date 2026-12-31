import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { authorization, createR2Store } from "./r2-store.mjs";

const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "id", R2_SECRET_ACCESS_KEY: "secret" };

test("the signature matches the PUT example in Amazon's Signature Version 4 documentation", () => {
  const header = authorization({
    method: "PUT",
    url: "https://examplebucket.s3.amazonaws.com/test%24file.text",
    region: "us-east-1",
    accessKeyId: "AKIAIOSFODNN7EXAMPLE",
    secretAccessKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
    headers: {
      date: "Fri, 24 May 2013 00:00:00 GMT",
      "x-amz-content-sha256": createHash("sha256").update("Welcome to Amazon S3.").digest("hex"),
      "x-amz-date": "20130524T000000Z",
      "x-amz-storage-class": "REDUCED_REDUNDANCY",
    },
  });
  assert.ok(header.endsWith("Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"), header);
});

// Answers with the given statuses in turn and records what arrived.
async function withServer(statuses, run) {
  const seen = [];
  const server = createServer(async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    seen.push({ method: request.method, url: request.url, headers: request.headers, body: Buffer.concat(chunks).toString() });
    response.writeHead(statuses[seen.length - 1] ?? 200).end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const dir = mkdtempSync(join(tmpdir(), "typealoud-r2-test-"));
  try {
    const store = createR2Store(env, { endpoint: `http://127.0.0.1:${server.address().port}`, retryDelayMs: 1 });
    const file = join(dir, "file");
    writeFileSync(file, "contents");
    await run(store, file, seen);
  } finally {
    server.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

test("an upload carries the file, its hash and its headers, and survives a passing server error", async () => {
  await withServer([503], async (store, file, seen) => {
    await store.put(file, "releases/current.json", "public, max-age=60");
    assert.equal(seen.length, 2);
    const { method, url, headers, body } = seen[1];
    assert.equal(`${method} ${url}`, "PUT /typealoud-models/releases/current.json");
    assert.equal(body, "contents");
    assert.equal(headers["x-amz-content-sha256"], createHash("sha256").update("contents").digest("hex"));
    assert.equal(headers["cache-control"], "public, max-age=60");
    assert.equal(headers["content-type"], "application/json");
    assert.match(headers.authorization, /Credential=id\/\d{8}\/auto\/s3\/aws4_request,/);
  });
});

test("a refused request fails at once, and missing credentials are named", async () => {
  await withServer([403], async (store, _file, seen) => {
    await assert.rejects(store.remove("releases/v1.0.0/a.dmg"), /DELETE releases\/v1\.0\.0\/a\.dmg: HTTP 403/);
    assert.equal(seen.length, 1);
  });
  assert.throws(() => createR2Store({ R2_ACCOUNT_ID: "account" }), /missing R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY/);
});
