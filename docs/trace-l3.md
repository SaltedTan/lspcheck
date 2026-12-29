# Why did L3 fail?

The [first check](../CONTRIBUTING.md#run-your-first-check) fails L3 when the stand-in accepts a second
`initialize` request. To see which reply caused the failure, use the binaries you built there. From the
repository root, choose a fresh output directory (`out` here).

```sh
target/debug/lspcheck --only L3 --transcripts out -- target/debug/lspcheck-standin --fault reinitialize
```

## Find the reply

Open `out/after-initialize.jsonl`. In the entries with `dir` set to `out`, look in `data` for the method
`initialize`. Skip the `initialized` notification. Take the **second** `initialize` request's `id` and
find the reply with that same `id` in the incoming data (`dir` set to `in`). Other messages can arrive
in between.

This excerpt omits the payloads. Your request IDs may differ.

```text
out  id 1200751018  method initialize
in   id 1200751018  result
```

The `result` shows that the stand-in accepted the request. L3 expects an error and checks that the server
can still answer requests afterwards.

## Compare with the clean stand-in

Replay the recorded conversation without the fault.

```sh
target/debug/lspcheck replay out/after-initialize.jsonl -- target/debug/lspcheck-standin
```

Find your request ID in the replay summary. This line shows how the reply changed.

```text
1200751018: result -> error -32600
```

On the left is the recorded `result`. On the right, the clean stand-in rejected the same request with
error `-32600`. [Replay](../README.md#reproducing-a-failure) repeats the recorded writes and compares
replies. To check that the server also keeps serving and get a fresh `PASS` for L3, run the check again.

```sh
target/debug/lspcheck --only L3 -- target/debug/lspcheck-standin
```

For a [bug report](../CONTRIBUTING.md#report-a-problem), include the command, versions, L3 detail line
and the request and reply fields that surprised you. [Sanitise the excerpt](../SECURITY.md#sharing-evidence-safely)
before sharing it. Keep the full transcript local. It can contain file contents and settings.
