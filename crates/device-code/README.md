# device-code

The code of 8 letters a new device shows and a device already on the account takes, the exchange
those letters open, and the join itself from both sides. The join is ops and queries of the program
in the `identity` role, whose guide spells them out for anyone who sends them by hand. This crate is
one client of them, which `ducktape`, git-remote-duck and the app link, so no two differ in a byte or
in what they do next.

It speaks to no node itself. Each caller implements `Network`, which is identity as that caller asks
it: `identity-client` by the interface its live code carries, the app by identity's contract crate.

| Side | What it does | What it sends identity |
| --- | --- | --- |
| The new device | `Landed::ask` asks to join and `Landed::found` shows the code once the request stands where the code leads | `ask_to_join`, `asking` |
| | `Joining::next` waits for an answer the code opens and puts the key on the account that signed it | `asking`, `asking_answers`, `of_key`, and the caller's `add_key` |
| | `Network::stop_asking`, unless the request ended in a join: from `Landed` on, whoever asked takes it back | `stop_asking` |
| The other device | `Request::find` reads a typed code and finds the key that asks, whose `fingerprint` both sides show | `asking` |
| | `Request::approve` signs the consent and seals it for the device that shows the code | `generation`, `answer_asking` |
| | `Request::let_in` waits until the key is on the account | `asking`, `of_key` |

A code typed wrong opens nothing, and only the new device can tell: it says so (`Unjoined::Unopened`)
and goes on waiting, while the other side waits for a join that the right code brings.

Under these, `Asker`, `Code` and `answer` are the letters and the exchange alone.

## The code

8 letters of `0123456789ABCDEFGHJKMNPQRSTVWXYZ`, shown as `KQ4M-9XPT`. The first 3 are the place of
the request, highest first, and the last 5 are the secret, 25 random bits. Typed in, case, spaces and
dashes do not count, `O` is `0`, and `I` and `L` are `1`.

## The exchange

SPAKE2 over Ed25519 (the `spake2` crate, the bytes of python-spake2):

- the password is the 5 secret letters in upper case;
- A is the new device, and its identity is borsh of the network's id as bytes, the key's scheme and
  the key;
- B is the answering device, and its identity is `ducktape:device-code:v1`;
- each side sends 33 bytes: `A` or `B`, then a point.

Both reach the same 32-byte key. The answer carries borsh of the `Consent` in ChaCha20-Poly1305 under
that key, with a nonce of zeros, since a key seals one message, and with the request's number, 8
bytes little-endian, as associated data.

Whoever does not know the 5 letters learns from one exchange whether one guess was right, and nothing
to try the others on later. So the number of answers a request takes bounds the guesses at its code.

The new device sends one hello and opens every answer with it. An answer it cannot open changes
nothing in it, so each is one guess, as an exchange of its own would be. It keeps the 32 bytes its
half was drawn from (`rand_chacha`'s ChaCha20) and begins that half anew for each answer.

## One exchange, byte by byte

`src/tests.rs` holds the crate to these. A client in another language checks itself with them; they
were computed apart from this crate, from the description above.

| | |
| --- | --- |
| network, scheme, key | `pond`, ed25519 (0), 32 bytes of `07` |
| request, place, code | 98305, 1, `001M-9XPT` |
| A's scalar | `bc44e5f70efca1749c4f164639b102dd202b20e1c286109af686266ed1361009` |
| B's scalar | `9a2aedeba3145d8f87e09062b185958c18b88eae77d7bcbcaf7bbde1f7d1bf04` |
| A's hello | `416617ba65579d4fdd3c749733e9cee8c8692a50246cab1d8ba89852bad3615e83` |
| B's hello | `42c7581838411e47ff1a348b9dddfc876c2fd1e17bd14dc19ed3b192d1f843f6fb` |
| the key | `c4a63efd482b9f393cc1c1bdd298e140030ce6ca7a154959c294992cf01bc523` |
| the consent | key 32 bytes of `08`, account 18, `expires_at` `u64::MAX`, proof 64 bytes of `09` |
| sealed | `71852c61c519d72fe7d4cd66222426ce63d3c3a5153c2e787c88500a2552d5351d4a0e698e8b2fffe7cdab11c82b2211627b703f56004c377d81b0a9afaba26dc789b46e41c6c9eb1dae4ab2fe4cd133058ebe93f177bf236b0070214673f7e5f17524b397f8fd2e8731dc7adb4d6f74a2dccb98bb0541fbca68d7804e39f34e5bf504f3354338db` |
