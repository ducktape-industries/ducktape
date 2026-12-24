# device-code

The code of 8 letters a new device shows and a device already on the account takes, and the exchange
those letters open. `git duck login` and the app link it on both sides, so the two never differ in a
byte. It sends nothing: a request and its answers are ops of the program in the `identity` role,
whose README says who may answer and what ends a request.

| Side | What it does |
| --- | --- |
| The new device | `Asker::new` draws the secret, `hello` goes into its request, `code` is what it shows once the request stands somewhere, `open` reads each answer |
| The other device | `Code::typed` reads what a person types, `Code::place` says where to look, `answer` seals a `Consent` for the device that shows the code |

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
