// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Offline guidance for a single check.

use lspcheck::checks::{self, Area, Basis, CATALOGUE};

pub(super) fn explain(id: &str) -> Option<String> {
    let check = CATALOGUE.iter().find(|check| check.id == id)?;
    let advice = guidance(check.id)?;
    let basis = match check.basis {
        Basis::Must => "Protocol requirement. A failure exits 1.",
        Basis::Should => "Protocol recommendation. Use --strict to fail the run on this check.",
        Basis::Policy => "lspcheck policy. Use --strict to fail the run on this check.",
    };
    let (args, note) = if check.area == Area::Mutation {
        (
            "--profile server.toml --mutate",
            "Use your original profile with a server command and a seed file from\n\
             [mutation].files or [document]. Pass the same --mutation-seed and case count.",
        )
    } else {
        (
            "-- ./my-server --stdio",
            "Use your server's stdio command and the original profile and flags. For a\n\
             mutation run, keep --mutate and pass the original seed with --mutation-seed.",
        )
    };
    Some(format!(
        "{id:<3} {:<6} {}\n{basis}\n\n\
         What to check\n{advice}\n\n\
         Rerun with transcripts\n  lspcheck --only {id} --transcripts trace {args}\n{note}\n\n\
         Use a new trace directory to avoid overwriting recordings. Keep transcripts\n\
         private because they can include complete files and settings.\n\n\
         Related specification\n{}\n",
        check.basis.label(),
        check.title,
        checks::spec_url(check),
    ))
}

fn guidance(id: &str) -> Option<&'static str> {
    Some(match id {
        "F1" => {
            "Inspect the raw stdout bytes around the first framing error. Send logs and\n\
             banners to stderr. Check for a blank CRLF line after the headers and a\n\
             complete JSON body of the declared length."
        }
        "F2" => {
            "Measure the final JSON body in UTF-8 bytes after escaping it. Compare that\n\
             count with the header on a reply containing non-ASCII text. Escaping all\n\
             such text is valid and can leave this check unexercised."
        }
        "F3" => {
            "Check that the reader keeps partial headers and bodies across reads. A read\n\
             can end inside a header name or even partway through a UTF-8 character."
        }
        "F4" => {
            "Find the two requests surrounding $/setTrace. If the second reply is missing,\n\
             check whether the reader discards buffered bytes after the first frame or\n\
             waits for more input while a complete frame is already available."
        }
        "F5" => {
            "Trace the input byte offset after each body containing multibyte text. Read\n\
             exactly Content-Length bytes before decoding so the next header stays intact."
        }
        "F6" => {
            "Compare the plain request with the one carrying Content-Type. Check whether\n\
             the parser expects a blank line immediately after Content-Length and rejects\n\
             the extra header before reaching the body."
        }
        "F7" => {
            "Compare the replies for charset=utf-8 and charset=utf8. If only the second\n\
             is missing, check whether the decoder recognises the spelling without a hyphen."
        }
        "F8" => {
            "Inspect the charset in the server's outgoing headers. A library may insert\n\
             a platform default. The header is optional and both utf-8 and utf8 work."
        }

        "J1" => {
            "Compare the request and reply ids before any type conversion. Look for a\n\
             map that converts numeric keys to strings or a parser that rounds numbers.\n\
             The numbers 7 and 7.0 match each other, but neither matches the string \"7\"."
        }
        "J2" => {
            "Trace the reported id back to the client's request in the same session. Look\n\
             for an early reply or two replies from competing success and error paths.\n\
             The check that sent a request handles a missing reply."
        }
        "J3" => {
            "Look for a response with a missing or null id after a notification. Check\n\
             that the dispatcher skips replies even when the method is unknown or the\n\
             notification handler throws an exception."
        }
        "J4" => {
            "Compare the errors for lspcheck/unknownRequest and $/lspcheck/unknownRequest.\n\
             Check that the dispatcher distinguishes requests from notifications before\n\
             ignoring an unfamiliar $/ notification."
        }
        "J5" => {
            "Inspect the reported JSON fields before deserialising them. Check that params\n\
             is an object or array when present, and that error.code is a signed 32-bit\n\
             integer and error.message a string. A null result still counts as a result."
        }
        "J6" => {
            "Match the four overlapping requests by id. Replies may arrive in any order.\n\
             Check whether concurrent handlers share a variable for the current id or\n\
             conflate a number with a numeric string."
        }
        "J7" => {
            "Follow the server's outgoing requests and the client's replies. Check when\n\
             the server frees each id for reuse. If service stalls after a reply, inspect\n\
             how the server handles that reply, including a null configuration value."
        }

        "L1" => {
            "Before initialize, trace workspace/symbol and workspace/didChangeConfiguration.\n\
             Check that the startup guard rejects the symbol request with -32002 and\n\
             silently drops the configuration notification."
        }
        "L2" => {
            "Find the first initialize exchange in the named scenario. Check that result\n\
             contains a capabilities object. Compare its positionEncoding with the client's\n\
             general.positionEncodings. UTF-16 is always allowed and is the default."
        }
        "L3" => {
            "Inspect the second initialize reply for an error with an integer code and a\n\
             string message. Compare the probes before and after it to see whether the\n\
             duplicate request reset the session or stopped the server."
        }
        "L4" => {
            "Match the shutdown id to its reply. A successful reply needs an explicit\n\
             null result. A well-formed error other than MethodNotFound is also allowed.\n\
             Check whether the shutdown handler ends the process before exit arrives."
        }
        "L5" => {
            "Follow workspace/symbol after the shutdown reply. Check whether normal method\n\
             dispatch still runs or the reader has already stopped. The server should\n\
             reject the request with -32600 and keep listening for exit."
        }
        "L6" => {
            "After shutdown, compare the exit notification with the process status. If\n\
             the process hangs, look for workers still waiting on input. Check whether\n\
             a launcher changes the server's exit status."
        }
        "L7" => {
            "Trace exit in the session with no shutdown request. Check that the exit\n\
             handler remembers whether shutdown ran and that any launcher preserves\n\
             the resulting status 1."
        }
        "L8" => {
            "Find the stdin close in the transcript. Check for a reader retrying at EOF\n\
             or workers waiting forever for an exit notification. Any exit status is\n\
             acceptable here."
        }
        "L9" => {
            "Identify the reported helper and check who stops it when the server exits.\n\
             If a daemon is meant to outlive the session, review the process names in\n\
             the profile's [allow].descendants."
        }

        "C1" => {
            "Follow params.id in $/cancelRequest to the original request. Check for\n\
             a dropped reply or two replies if completion races cancellation. A normal\n\
             result, RequestCancelled or another error can all be valid."
        }
        "C2" => {
            "Check that looking up an unknown or completed id is harmless. Inspect the\n\
             next probe for a reply. A second reply for a finished id could be a late\n\
             duplicate, so its cause can be ambiguous."
        }
        "C3" => {
            "Look for an id-less MethodNotFound error naming $/cancelRequest. The id\n\
             inside params identifies the original request. The cancellation notification\n\
             itself needs no acknowledgement."
        }

        "D1" => {
            "Recount the reported offset from the start of its line using the negotiated\n\
             encoding. Look for a split UTF-8 sequence or UTF-16 surrogate pair. Positions\n\
             past the line end are excluded because clients can clamp them."
        }
        "D2" => {
            "Compare params.version in publishDiagnostics with the document versions\n\
             sent for that URI. Check for an internal server counter. Older versions\n\
             and diagnostics with no version are both allowed."
        }
        "D3" => {
            "Rebuild the text after didChange. Apply incremental edits in order, counting\n\
             each range against the text left by the previous edit. Check whether a\n\
             cached line index still describes the old text."
        }
        "D4" => {
            "Compare the replies for the file on disk, the missing file and the follow-up\n\
             probe. Check for an unchecked lookup in the open document list. Reading\n\
             from disk or returning an error is fine."
        }
        "D5" => {
            "Rebuild the line starts in crlf.txt. Count CRLF once and a lone CR or LF\n\
             once each. Check whether the parser and position converter use different\n\
             rules or one of them normalises line endings."
        }
        "D6" => {
            "Pair each array entry with the requested position at the same index. Check\n\
             for dropped or reordered entries, then walk up the parent ranges looking\n\
             for a boundary that excludes part of the child."
        }

        "K1" => {
            "Compare the method named in the error with the capabilities returned by\n\
             initialize and the handlers registered for that language. Check the\n\
             profile's [document] and any document selector. Other errors can be valid."
        }
        "K2" => {
            "Follow the reported field path in the result or params for the named method.\n\
             Compare the value with the expected type. A common cause is serialising an\n\
             absent optional field as null when its type does not allow null."
        }

        "R1" => {
            "Find the malformed body and the next request. Check whether a JSON parse\n\
             error stops the read loop or consumes bytes from the next header. Ignoring\n\
             the bad body is fine if the next request gets a reply."
        }
        "R2" => {
            "Find the numeric value where the method expects an object or string. Check\n\
             that the server replies with an error and answers the next request.\n\
             InvalidParams is preferred, but other errors count too."
        }
        "R3" => {
            "Look for a size limit or memory spike during didOpen. The server can decline\n\
             the file. Check the next request against --startup-timeout and vary\n\
             --large-document-mib to locate a size threshold."
        }
        "R4" => {
            "Compare each unanswered id with the unmatched replies. Check whether 0 or\n\
             an empty string is treated as an absent id, or a long or non-ASCII id is\n\
             truncated during serialisation."
        }

        "M1" => {
            "Find the case and edit just before the process exited or stdout closed.\n\
             Inspect stderr for a parser crash on incomplete source and check whether\n\
             the same edit failed when run in isolation."
        }
        "M2" => {
            "Find the reported method in the named case and look for a reply with the\n\
             same id within --timeout. Check for work blocked on parsing. Even a\n\
             ContentModified error counts as a reply."
        }
        "M3" => {
            "Inspect the first difference after restoring the clean text. Check for stale\n\
             caches and review expect and no_errors in [mutation.recovery]. A failure\n\
             needs evidence that contradicts a confirmed expectation."
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_check_has_distinct_guidance_and_a_rerun() {
        let mut advice = HashSet::new();
        for check in CATALOGUE {
            let id = check.id;
            let text = explain(id).unwrap_or_else(|| panic!("missing explanation for {id}"));
            let tip = guidance(id).unwrap();
            assert!(!tip.trim().is_empty() && advice.insert(tip), "{id}");
            assert!(text.contains(tip) && text.contains(check.title), "{id}");
            assert!(text.contains(check.basis.label()) && text.contains(&checks::spec_url(check)), "{id}");
            assert!(text.contains(&format!("lspcheck --only {id} --transcripts ")), "{id}");
            assert!(text.ends_with('\n'), "{id}");
            if check.area == Area::Mutation {
                assert!(text.contains("--profile ") && text.contains("--mutate"), "{id}");
            }
        }
    }

    #[test]
    fn only_exact_catalogue_ids_are_accepted() {
        for id in ["", "l4", "L4 ", " L4", "L04", "L4,L5", "Z9"] {
            assert_eq!(explain(id), None, "{id:?}");
        }
    }
}
