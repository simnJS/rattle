# rattle-crypto

SHA-2 (256, 384, 512), HMAC with each of the three, SHA-1 and HMAC-SHA-1 (for one-time codes only), RSA and P-384 signature verification, HKDF, PBKDF2, ChaCha20-Poly1305, AES-128-GCM, AES-256-GCM, X25519, ECDSA P-256,
random bytes from the operating system and constant-time compare for Rattle.

## Read this first

This is plain Rust, **tested**, and only ten of its parts are **proved**: SHA-256, SHA-384, SHA-512, then
HMAC-SHA-256 on top of SHA-256, HKDF-SHA-256 and PBKDF2-HMAC-SHA-256 on top of that HMAC, the ChaCha20 cipher and Poly1305,
the result of the constant-time compare `ct::eq`, and the AEAD ChaCha20-Poly1305 on top of those three (see [SHA-256 is proved](#sha-256-is-proved),
[SHA-512 and SHA-384 are proved](#sha-512-and-sha-384-are-proved), [HMAC-SHA-256 is proved](#hmac-sha-256-is-proved),
[HKDF-SHA-256 is proved](#hkdf-sha-256-is-proved), [PBKDF2-HMAC-SHA-256 is proved](#pbkdf2-hmac-sha-256-is-proved),
[ChaCha20 is proved](#chacha20-is-proved), [Poly1305 is proved](#poly1305-is-proved), [`ct::eq` is proved](#cteq-is-proved)
and [The AEAD of ChaCha20-Poly1305 is proved](#the-aead-of-chacha20-poly1305-is-proved)).
No theorem covers anything else, and no
AnTT specification of the rest exists yet (the plan is `rfcs/0000-https.md`). It has had
**no outside review**. **Nothing about timing is checked by a machine**: the
code is written to avoid branches and indexes that depend on secrets, but no
tool has confirmed that the running time is independent of them, and it does not
wipe keys from memory. Do not rely on it to guard anything on the internet.

## SHA-256 is proved

Rattle proves that `sha256`, `compress256` and the streaming `Sha256` compute the SHA-256 of
FIPS 180-4 (#1037, point 2). Three things hold the proof:

- `specs/Lib.antt`: FIPS 180-4's SHA-256 in AnTT, written from the standard. Each definition names its
  section: the functions of 4.1.2, the constants of 4.2.2, the padding of 5.1.1, the blocks and words of
  5.2.1, the starting value of 5.3.3 and the computation of 6.2.2. NIST's three examples for SHA-256
  (`abc`, the 56-byte message of two blocks, and the empty message) are computed from it and must give
  the published digests, or the specification does not check.
- `src/sha256.rt`: the SHA-256 of `src/sha2.rs`, with contracts, in Rattle's Rust dialect. rustc cannot
  read contracts, so `src/sha2.rs` has the same text without them between its marks `BEGIN src/sha256.rt`
  and `END src/sha256.rt`, and its test `sha2::proved::text_is_that_of_sha256_rt` fails if the two differ
  by anything but the contracts. Change both together.
- `proofs/`: the proofs of the contracts.

| Function | What Rattle proves |
|---|---|
| `compress256(h, block)` | For a block of 64 bytes, `h` afterwards is `specs.compress h block`: the message schedule, the 64 rounds and the final addition of 6.2.2 |
| `pad(msg, block_len, bitlen, len_bytes)` | The result is `msg`, the byte `0x80`, zeros, then the last `len_bytes` bytes of `bitlen`, big-endian, with the fewest zeros that end on a whole block (5.1.1 when `block_len` is 64 and `len_bytes` is 8) |
| `finish256(h, rest, bitlen)` | The digest of `rest` padded for a message of `bitlen` bits, its blocks compressed from `h` |
| `sha256(msg)` | `result ≡ specs.sha256 msg`, the SHA-256 of FIPS 180-4 |
| `Sha256::new()` | The hasher holds the empty message |
| `Sha256::update(data)` | If the hasher held a message `m`, it now holds `m ++ data` |
| `Sha256::finish()` | If the hasher holds `m`, the result is `specs.sha256 m` |

"Holds" is `specs.Holds`: the state is the hash value of the whole blocks of `m`, the buffer is the bytes
of `m` after them, and the count is the length of `m`. So `new`, any number of `update` calls, then `finish`
give the SHA-256 of the pieces put together, however the message was cut.

Check the proof with:

    cd stack/crypto && bazel build //:sha256

It needs the compiler in `rattle/build/rattle` (download it or run `rattle/bootstrap.sh`, as
`rattle/README.md` says). `bazel run //:sha256.dev` lists each goal and the facts it was given.

What the proof does not say:

- **It is partial.** Each contract holds if the function returns. That every loop ends and that
  nothing panics (an index, the `+=` on the length) is not proved. A panic stops the program; it never
  gives a wrong digest.
- **Nothing about time.** Constant time is out of scope (#1037).
- **The compilers are trusted.** Rattle proves the text of `src/sha256.rt`; the code that runs is
  `src/sha2.rs`, built by rustc, and the test above only says the two texts are the same. That this text
  means the same thing to rustc and to Rattle is assumed, and neither compiler is verified.
- **`Clone`** has no contract.
- **The rest is not proved** by this proof. SHA-384, SHA-512, HMAC-SHA-256, HKDF-SHA-256, PBKDF2-HMAC-SHA-256,
  ChaCha20, Poly1305, `ct::eq` and the AEAD of ChaCha20-Poly1305 have proofs of their own below; SHA-1 and every
  other module are not proved.

## SHA-512 and SHA-384 are proved

Rattle proves that `sha512`, `sha384`, `compress512` and the streaming `Sha512` and `Sha384` compute the
SHA-512 and the SHA-384 of FIPS 180-4 (#1037), the same way as SHA-256 above. The crate is a Bazel package of
its own, `sha512/`, since a package's `specs/` and `proofs/` belong to its one crate:

- `sha512/specs/Lib.antt`: FIPS 180-4's SHA-512 and SHA-384 in AnTT, written from the standard. Each
  definition names its section: the 64-bit addition and the functions of 4.1.3, the constants of 4.2.3, the
  padding of 5.1.2 (1024-bit blocks, a 128-bit length), the words of 5.2.2, the starting values of 5.3.4 and
  5.3.5, the 80 rounds of 6.4.2, and SHA-384 as the first 48 bytes (6.5). `SHR` and `Maj` are taken from
  `specs/Lib.antt`, which FIPS defines the same way for both word sizes. NIST's three examples for each
  (`abc`, the 112-byte message of two blocks, and the empty message) are computed from it and must give the
  published digests, or the specification does not check.
- `sha512/src/sha512.rt`: the SHA-512 and SHA-384 of `src/sha2.rs`, with contracts. `src/sha2.rs` has the
  same text without them between its marks `BEGIN sha512/src/sha512.rt` and `END sha512/src/sha512.rt`, and
  its test `sha2::proved::text_is_that_of_sha512_rt` fails if the two differ by anything but the contracts.
  Change both together.
- `sha512/proofs/`: the proofs of the contracts.

| Function | What Rattle proves |
|---|---|
| `compress512(h, block)` | For a block of 128 bytes, `h` afterwards is `specs.compress h block`: the message schedule, the 80 rounds and the final addition of 6.4.2 |
| `hash512(start, msg)` | The digest of `msg`, all 64 bytes of it, from the starting value `start`: `specs.hash start msg` |
| `State512::new(start)` | The state holds the empty message, from `start` |
| `State512::update(data)` | If the state held a message `m` from some `H`, it now holds `m ++ data` from the same `H` |
| `State512::finish()` | If the state holds `m` from `H`, the result is `specs.hash H m`: `m` padded as 5.1.2 says, and its blocks compressed from `H` |
| `sha512(msg)` | `result ≡ specs.sha512 msg`, the SHA-512 of FIPS 180-4 |
| `sha384(msg)` | `result ≡ specs.sha384 msg`, the SHA-384 of FIPS 180-4 |
| `Sha512::new()`, `Sha384::new()` | The hasher holds the empty message, from the starting value of 5.3.5 or 5.3.4 |
| `Sha512::update(data)`, `Sha384::update(data)` | If the hasher held a message `m`, it now holds `m ++ data` |
| `Sha512::finish()` | If the hasher holds `m`, the result is `specs.sha512 m` |
| `Sha384::finish()` | If the hasher holds `m`, the result is `specs.sha384 m` |

"Holds" is `sha512/specs/Lib.antt`'s `Holds`, as for SHA-256 but with blocks of 128 bytes: the state is the
hash value of the whole blocks of `m`, the buffer is the bytes of `m` after them, and the count is the length
of `m`. So `new`, any number of `update` calls, then `finish` give the SHA-512 or the SHA-384 of the pieces put
together, however the message was cut.

Check the proof with:

    cd stack/crypto && bazel build //:sha512

It needs the compiler in `rattle/build/rattle`, as for SHA-256. `bazel run //sha512:sha512.dev` lists each goal
and the facts it was given.

What the proof does not say, as for SHA-256:

- **It is partial.** Each contract holds if the function returns. That every loop ends and that nothing panics
  (an index, the `+=` on the length, the `* 8` that turns it into bits) is not proved. A panic stops the
  program; it never gives a wrong digest. The length is a `u128`, so only a message of 2^125 bytes or more
  would make the `* 8` overflow.
- **Nothing about time.** Constant time is out of scope (#1037).
- **The compilers are trusted.** Rattle proves the text of `sha512/src/sha512.rt`; the code that runs is
  `src/sha2.rs`, built by rustc, and the test above only says the two texts are the same.
- **`Clone`** has no contract.
- **The rest is not proved**, but for HMAC-SHA-256, HKDF-SHA-256, PBKDF2-HMAC-SHA-256, ChaCha20, Poly1305,
  `ct::eq` and the AEAD of ChaCha20-Poly1305 (below): HMAC-SHA-384, HMAC-SHA-512, SHA-1 and every other module.

## HMAC-SHA-256 is proved

Rattle proves that `hmac_sha256` and the streaming `HmacSha256` compute the HMAC of FIPS 198-1 and
RFC 2104 with SHA-256 (#1037, point 2), on top of the proved SHA-256 above. It is a crate of its own,
`hmac/`, which depends on the `sha256` crate, since a crate's proofs are its folder's `proofs/`:

- `hmac/specs/Lib.antt`: FIPS 198-1's HMAC in AnTT, over the SHA-256 of `specs/Lib.antt`. K0 is the key
  hashed if it is longer than 64 bytes, then zero bytes up to 64 (steps 1 to 3); `ipad` is `0x36` and
  `opad` is `0x5c`; and `hmac K text` is `H((K0 ⊕ opad) || H((K0 ⊕ ipad) || text))` (steps 4 to 9). The
  test cases 1 to 7 of RFC 4231, section 4, are computed from it and must give the published tags, or the
  specification does not check. Cases 6 and 7 have a key longer than a block; case 5 is checked on the
  first 128 bits, the only ones the RFC gives.
- `hmac/src/hmac.rt`: the HMAC-SHA-256 of `src/hmac.rs`, with contracts. It calls `sha256` and `Sha256`
  of the `sha256` crate and uses only what their contracts say. `src/hmac.rs` has the same text without
  the contracts between its marks `BEGIN hmac/src/hmac.rt` and `END hmac/src/hmac.rt`, and its test
  `hmac::proved::text_is_that_of_hmac_rt` fails if the two differ by anything but the contracts and the
  `use` lines. Change both together.
- `hmac/proofs/`: the proofs of the contracts.

| Function | What Rattle proves |
|---|---|
| `HmacSha256::new(key)` | The MAC holds `key` and the empty message: its SHA-256 hasher has read K0 ⊕ ipad, and it keeps K0 ⊕ opad |
| `HmacSha256::update(data)` | If the MAC held `key` and a message `m`, it now holds `key` and `m ++ data` |
| `HmacSha256::finish()` | If the MAC holds `key` and `m`, the result is `specs.hmac key m`, the HMAC of FIPS 198-1 |
| `hmac_sha256(key, msg)` | `result ≡ specs.hmac key msg` |

"Holds" is `specs.Holds` in `hmac/specs/Lib.antt`: the inner hasher holds (K0 ⊕ ipad) || m, in the sense
of the SHA-256 `Holds`, and the outer pad is K0 ⊕ opad. So `new`, any number of `update` calls, then
`finish` give the HMAC of the pieces put together, however the message was cut.

Check the proof with:

    cd stack/crypto && bazel build //:hmac

`//:hmac` stands for `//hmac`, and it checks the `sha256` crate too. `bazel run //hmac:hmac.dev` lists each
goal and the facts it was given.

What the proof does not say, beyond what the SHA-256 proof leaves out (it is partial, says nothing about
time, and trusts both compilers):

- **`verify`** is not in the proved text and has no contract. The `ct::eq` it compares the tag with is
  proved on its own (see [`ct::eq` is proved](#cteq-is-proved)), but no theorem joins the two.
- **`Clone`** has no contract.
- **The key is not wiped**, as before; nothing about memory after a drop is stated.
- **Not proved**: HMAC-SHA-384, HMAC-SHA-512 and HMAC-SHA-1. HKDF (RFC 5869) and PBKDF2 (RFC 8018) with
  this HMAC are proved in the two sections below.

## HKDF-SHA-256 is proved

Rattle proves that `extract`, `expand` and `expand_label` compute the HKDF of RFC 5869 with HMAC-SHA-256
and the `HKDF-Expand-Label` of TLS 1.3 (RFC 9846, 7.1) (#1037, point 2), on top of the proved HMAC-SHA-256
above. It is a crate of its own, `hkdf/`, which depends on the `hmac` crate:

- `hkdf/specs/Lib.antt`: RFC 5869 in AnTT, over the HMAC of `hmac/specs/Lib.antt`. `extract salt IKM` is
  `HMAC(salt, IKM)` (2.2); `T(0)` is empty and `T(i)` is `HMAC(PRK, T(i-1) | info | i)`, and
  `expand PRK info L` is the first L bytes of `T(1) | ... | T(N)` with N = ceil(L / HashLen) (2.3).
  `HkdfLabel` is the structure of RFC 9846, 7.1 (the length on two bytes, then the label with its
  `tls13 ` prefix and the context, each after its length on one byte), and `expand_label` is `expand` with
  it as `info`. The PRK and the OKM of the SHA-256 test cases 1 to 3 of RFC 5869, appendix A, and four
  values of the key schedule of RFC 8448, section 3 (the early secret, the `derived` secret, and the
  server's handshake key and IV), are computed from it and must give the published bytes, or the
  specification does not check.
- `hkdf/src/hkdf.rt`: the HKDF of `src/hkdf.rs` (its constants, `Error`, `extract`, `expand`, the private
  `hkdf_label` and `expand_label`), with contracts. It calls `hmac_sha256` and `HmacSha256` of the `hmac`
  crate and uses only what their contracts say. `src/hkdf.rs` has the same text without the contracts
  between its marks `BEGIN hkdf/src/hkdf.rt` and `END hkdf/src/hkdf.rt`, and its test
  `hkdf::proved::text_is_that_of_hkdf_rt` fails if the two differ by anything but the contracts and the
  header. Change both together.
- `hkdf/proofs/`: the proofs of the contracts.

| Function | What Rattle proves |
|---|---|
| `extract(salt, ikm)` | `result ≡ specs.extract salt ikm`, HKDF-Extract (2.2) |
| `expand(prk, info, out)` | With a `prk` of 32 bytes or more and an `out` of 8160 bytes (255 × 32) or less: `Ok`, and `out` is `specs.expand prk info (length out)`, HKDF-Expand (2.3). Otherwise `KeyTooShort` for a shorter `prk` (checked first) or `OutputTooLong` for a longer `out`, and `out` is left as it was |
| `hkdf_label(label, context, length)` (private) | With a label of 1 to 249 bytes, a context of 255 bytes or less and a `length` of 8160 or less: `Ok (specs.HkdfLabel label context length)`. Otherwise `LabelLength`, `ContextTooLong` or `OutputTooLong`, the first that applies in that order |
| `expand_label(secret, label, context, out)` | `Ok`, and `out` is `specs.expand_label secret label context (length out)`, when the label, the context, the length of `out` and the key are all within bounds. Otherwise the error of the first that is not, in that order, and `out` is left as it was |

Check the proof with:

    cd stack/crypto && bazel build //:hkdf

`//:hkdf` stands for `//hkdf`, and it checks the `hmac` and `sha256` crates too. `bazel run //hkdf:hkdf.dev`
lists each goal and the facts it was given.

What the proof does not say, beyond what the SHA-256 proof leaves out (it is partial, says nothing about
time, and trusts both compilers):

- **The salt is taken as given.** RFC 5869 says a salt that is not provided is HashLen zero bytes.
  `extract` hashes the bytes it gets; an empty salt gives the PRK of 32 zero bytes only because HMAC pads
  its key with zeros. No theorem states that in general; the early secret of RFC 8448, computed from an
  empty salt, checks it once.
- **`Error`'s `Display`** is after the END mark: tested, not proved.
- **The key schedule of TLS is not here.** `Derive-Secret` and the order of the secrets are the TLS
  code's; only `HkdfLabel` and `expand_label` are proved.
- **`Clone`** has no contract. `expand` copies the keyed MAC with the derived `Clone` of `HmacSha256`, and
  the proof uses only what the derive states: each field is cloned.
- **The keys are not wiped**, as before.

## PBKDF2-HMAC-SHA-256 is proved

Rattle proves that `pbkdf2_sha256` computes PBKDF2 of RFC 8018, 5.2, with HMAC-SHA-256 as the PRF
(#1037, point 2), on top of the proved HMAC-SHA-256 above. It is a crate of its own, `pbkdf2/`, which
depends on the `hmac` crate:

- `pbkdf2/specs/Lib.antt`: RFC 8018, 5.2, in AnTT, over the HMAC of `hmac/specs/Lib.antt`. `INT i` is `i`
  on four bytes, big-endian; `U_1` is `PRF(P, S || INT(i))` and `U_j` is `PRF(P, U_{j-1})`; `F(P, S, c, i)`
  is `U_1 xor U_2 xor ... xor U_c`; and the key is the first dkLen bytes of `T_1 || T_2 || ... || T_l` with
  l = ceil(dkLen / hLen) (steps 2 to 5). The first vector of RFC 7914, section 11 (c = 1, 64 bytes, so two
  blocks), is computed from it and must give the published bytes, or the specification does not check;
  so must two keys with c = 2 and c = 3, which check the xor of several U. Those two come from Python's
  `hashlib.pbkdf2_hmac`, not from an RFC.
- `pbkdf2/src/pbkdf2.rt`: `Error` and `pbkdf2_sha256` of `src/pbkdf2.rs`, with contracts. It calls
  `HmacSha256` of the `hmac` crate and uses only what its contracts say. `src/pbkdf2.rs` has the same text
  without the contracts between its marks `BEGIN pbkdf2/src/pbkdf2.rt` and `END pbkdf2/src/pbkdf2.rt`,
  and its test `pbkdf2::proved::text_is_that_of_pbkdf2_rt` fails if the two differ by anything but the
  contracts and the header. Change both together.
- `pbkdf2/proofs/`: the proofs of the contracts.

| Function | What Rattle proves |
|---|---|
| `pbkdf2_sha256(password, salt, iterations, out)` | With `iterations` of 1 or more and an `out` of 1 to (2^32 − 1) × 32 bytes: `Ok`, and `out` is `specs.pbkdf2 password salt iterations (length out)`. With `iterations` = 0, `NoIterations`; with an empty `out`, `NoOutput`; and `out` is then left as it was |

Check the proof with:

    cd stack/crypto && bazel build //:pbkdf2

`//:pbkdf2` stands for `//pbkdf2`, and it checks the `hmac` and `sha256` crates too.
`bazel run //pbkdf2:pbkdf2.dev` lists each goal and the facts it was given.

What the proof does not say, beyond what the SHA-256 proof leaves out (it is partial, says nothing about
time, and trusts both compilers):

- **Step 1 is not in the code.** RFC 8018 refuses a dkLen over (2^32 − 1) × hLen ("derived key too
  long"). The code does not check it, so the contract says nothing about an `out` over 128 GiB.
- **The second vector of RFC 7914 is not computed from the spec.** It has c = 80000, and evaluating the
  spec by reduction already stops at the kernel's step limit (50,000,000 steps a task) at c = 4000, while
  a check with c = 400 took about ten seconds in all. The proof covers every c; the vectors only check the spec. That vector
  is still a test of the code, in `mod tests`.
- **`Clone`** has no contract. The loop copies the keyed MAC with the derived `Clone` of `HmacSha256`, and
  the proof uses only what the derive states: each field is cloned.
- **The password is not wiped**, nor any U or T.

## ChaCha20 is proved

Rattle proves that `block` and `apply` compute the ChaCha20 of RFC 8439, sections 2.1 to 2.4 (#1037,
point 3). It is a crate of its own, `chacha20/`, with no other dependency than `std`:

- `chacha20/specs/Lib.antt`: RFC 8439's ChaCha20 in AnTT, written from the RFC. Each definition names its
  section: the quarter round on four words with `+` modulo 2^32, `^` and `<<<` (2.1), `QUARTERROUND` on the
  state (2.2), the state of the four constants, the key and the nonce as little-endian words and the block
  counter, `inner_block` (a column round then a diagonal round), ten of them, the addition of the first
  state and the little-endian serialization (2.3 and its pseudocode, 2.3.1), and `encrypt` (chacha20_encrypt),
  which xors block j of the plaintext with the block function at `counter + j` and cuts the last block (2.4,
  2.4.1). The test vectors 2.1.1, 2.2.1, 2.3.2 and 2.4.2 and those of appendix A.1 (1 and 2) and A.2 (1
  and 2) are computed from it and must give the published words and bytes, or the specification does not
  check; all eight take a few seconds together.
- `chacha20/src/chacha20.rt`: the ChaCha20 of `src/chacha20.rs` (its constants, `CounterOverflow`,
  `quarter_round`, `twenty_rounds`, `word`, `block`, `fits` and `apply`), with contracts. `src/chacha20.rs`
  has the same text without the contracts between its marks `BEGIN chacha20/src/chacha20.rt` and
  `END chacha20/src/chacha20.rt`, and its test `chacha20::proved::text_is_that_of_chacha20_rt` fails if the
  two differ by anything but the contracts and the header. Change both together.
- `chacha20/proofs/`: the proofs of the contracts.

| Function | What Rattle proves |
|---|---|
| `quarter_round(s, a, b, c, d)` (private) | For four different indices, `s` afterwards is `specs.QUARTERROUND s a b c d`: the quarter round of 2.1 on those four words of the state, done in place in the code |
| `twenty_rounds(s)` (private) | `s` afterwards is `specs.rounds s 10`: ten runs of `inner_block` (2.3.1) |
| `word(bytes)` (private) | The first four bytes as a little-endian word |
| `block(key, counter, nonce)` | `result ≡ specs.block key counter nonce`, chacha20_block of 2.3 |
| `fits(counter, len)` (private) | `result ≡ leb (counter + (len + 63) / 64) (2 ^ 32)`: the blocks `counter` to `counter + ceil(len / 64) - 1` all have a number of 32 bits |
| `apply(key, counter, nonce, data)` | If `counter + ceil(length data / 64) ≤ 2^32`: `Ok`, and `data` is `specs.encrypt key counter nonce data`, chacha20_encrypt of 2.4. Otherwise `CounterOverflow`, and `data` is left as it was |

Check the proof with:

    cd stack/crypto && bazel build //:chacha20

`//:chacha20` stands for `//chacha20`. `bazel run //chacha20:chacha20.dev` lists each goal and the facts it
was given.

What the proof does not say, beyond what the SHA-256 proof leaves out (it is partial, says nothing about
time, and trusts both compilers):

- **Past block 2^32 − 1 is the code's choice.** RFC 8439 gives the counter 32 bits and says nothing of what
  follows its last value. The contract of `apply` states the code's rule: the last block, number
  `u32::MAX`, may be used, and data that would need one more is refused before a byte changes.
- **`CounterOverflow`'s `Display` and `Error`** are after the END mark: tested, not proved.
- **Poly1305 and the AEAD** are not part of this proof. Poly1305 (`src/poly1305.rs`) and the AEAD
  construction (`src/aead.rs`) have their own, below; the AEAD's uses only this one's contracts.
- **The key is not wiped**, nor the state or the key stream.

## Poly1305 is proved

Rattle proves that `mac` and the streaming `Poly1305` compute the Poly1305 of RFC 8439, section 2.5 (#1037,
point 3), and that the arithmetic in five limbs under them is arithmetic modulo p = 2^130 − 5. It is a crate of
its own, `poly1305/`, which uses only Rattle's `std`:

- `poly1305/specs/Lib.antt`: section 2.5 in AnTT, over natural numbers with no bound, with the names of the
  pseudo-code of 2.5.1. `le_bytes_to_num` reads bytes little-endian; r is the first 16 bytes of the key,
  clamped (an `and` with 0x0ffffffc0ffffffc0ffffffc0fffffff), and s the last 16; each block of 16 bytes, the
  last one maybe shorter, is read with the byte 1 after it and added to the accumulator, which is then
  multiplied by r modulo p; the tag is the accumulator plus s, written as its 16 low bytes, little-endian
  (so modulo 2^128). `pad16` is the zero padding of section 2.8. The example of 2.5.2 and the eleven test
  vectors of appendix A.3 (#5 to #11 are the edge cases of the final reduction and of the addition of s) are
  computed from it and must give the published tags, or the specification does not check; all twelve take
  well under a second.
- `poly1305/src/poly1305.rt`: the code of `src/poly1305.rs` (its constants, `limbs`, `mul`, `carry`, `freeze`,
  `Poly1305` and `mac`), with contracts. `src/poly1305.rs` has the same text without the contracts between
  its marks `BEGIN poly1305/src/poly1305.rt` and `END poly1305/src/poly1305.rt`, and its test
  `poly1305::proved::text_is_that_of_poly1305_rt` fails if the two differ by anything but the contracts and
  the header. Change both together.
- `poly1305/proofs/`: the proofs of the contracts.

The value of five limbs is `h0 + h1·2^26 + h2·2^52 + h3·2^78 + h4·2^104` (`specs.value`).

| Function | What Rattle proves |
|---|---|
| `limbs(t)` (private) | The value of the limbs is `t`, and each limb is below 2^26 |
| `mul(a, r)` (private) | The value of the result is the product of the values of `a` and `r`, modulo p |
| `carry(h)` (private) | The value of `h` stays the same modulo p; every limb is then below 2^26 but limb 1, which is below 2^26 + 2^15; and if `h` was already in that form, limb 1 is below 2^26 too |
| `freeze(h)` (private) | The value of the result is that of `h` modulo p, so below p, and each limb is below 2^26 |
| `Poly1305::new(key)` | The state holds the key and the empty message (`specs.Holds`): r clamped and s of the key, an accumulator of 0 and no bytes in the buffer |
| `Poly1305::block(m, top)` (private) | r, s and the buffer stay, and the new accumulator is `(h + m + top·2^104)·r` modulo p |
| `update(data)` | If the state holds the key and a message m, it then holds the key and m followed by `data`: its accumulator is, modulo p, the RFC's after the whole blocks of the message, and its buffer holds the bytes after them |
| `pad_to_block()` | If the state holds m, it then holds m followed by `pad16 m`: zeros up to the next multiple of 16 bytes, none at one |
| `finish()` | If the state holds the key and m, the result is `specs.poly1305_mac m key`, the tag of RFC 8439 |
| `mac(key, msg)` | `result ≡ specs.poly1305_mac msg key` |

So `new`, any number of `update`s, however the message is split, and `finish` give the RFC's tag.

Check the proof with:

    cd stack/crypto && bazel build //:poly1305

`//:poly1305` stands for `//poly1305`. It needs the compiler in `rattle/build/rattle`, as for SHA-256.
`bazel run //poly1305:poly1305.dev` lists each goal and the facts it was given.

What the proof does not say, beyond what the SHA-256 proof leaves out (it is partial, says nothing about
time, and trusts both compilers):

- **No overflow is proved away.** The code is in Rust's dialect, where an arithmetic overflow stops the
  program, so each contract says what holds if the function returns, and none needs the bounds on the limbs.
  That those bounds keep every sum and product below 2^64, so that nothing stops, is argued in the module doc
  and tested, not proved. In a build with overflow checks, as the tests are, a stop never gives a wrong tag; a
  plain `rustc -O` build has no such checks and would wrap.
- **Only Poly1305.** ChaCha20 is not part of this proof (it has its own, above), nor the AEAD construction of
  section 2.8, which has its own below. `pad_to_block` is proved here to add `pad16`; that the AEAD calls it
  where 2.8 says is proved there.
- **One key, one message** is the caller's rule; nothing here can check it. The one-time key is not wiped.

## `ct::eq` is proved

Rattle proves what `ct::eq` answers: true exactly when its two byte slices are equal (#1037, point 3). It is a
crate of its own, `ct/`, with no other dependency than `std`:

- `ct/src/ct.rt`: `eq` of `src/ct.rs`, with its contract. `src/ct.rs` has the same text without the contract
  between its marks `BEGIN ct/src/ct.rt` and `END ct/src/ct.rt`, and its test
  `ct::proved::text_is_that_of_ct_rt` fails if the two differ by anything but the contract and the header.
  Change both together.
- `ct/proofs/`: the invariant of its loop and the proof. It needs no specification of its own: the
  contract is the equality of two lists of bytes.

| Function | What Rattle proves |
|---|---|
| `eq(a, b)` | `result ≡ true` if and only if `a ≡ b`: the same length and the same byte at each index |

Check the proof with:

    cd stack/crypto && bazel build //:ct

`//:ct` stands for `//ct`. `bazel run //ct:ct.dev` lists each goal and the facts it was given.

What the proof does not say, beyond what the SHA-256 proof leaves out (it is partial and trusts both
compilers):

- **Nothing about time**, which is what the function is for. The contract is about its result only. That
  the loop reads every byte whatever they are, and that `|=` and `^` do not branch, is in the code and
  its doc, not in a theorem, and nothing checks the compiled code.
- **Two lengths that differ** give `false` at once. The length is not a secret here, as the code says.

## The AEAD of ChaCha20-Poly1305 is proved

Rattle proves that `seal`, `open` and their in-place forms compute AEAD_CHACHA20_POLY1305 of RFC 8439,
sections 2.6 and 2.8 (#1037, point 3), on top of the proved ChaCha20, Poly1305 and `ct::eq` above. It is a
crate of its own, `aead/`, which depends on the crates `chacha20`, `poly1305` and `ct` and uses only what
their contracts say:

- `aead/specs/Lib.antt`: sections 2.6 and 2.8 in AnTT, over `block` and `encrypt` of `chacha20/specs/` and
  `poly1305_mac` and `pad16` of `poly1305/specs/`, with the names of the pseudo-code of 2.6.1 and 2.8.1.
  `poly1305_key_gen` is the first 32 bytes of the block with counter 0; `mac_data` is the additional data,
  `pad16` of it, the ciphertext, `pad16` of it, then the two lengths on 8 bytes, little-endian; the
  ciphertext is `encrypt` from counter 1; `seal` is the ciphertext followed by its tag; and `unseal` gives
  the plaintext only if the last 16 bytes are the tag of the rest. `P_MAX`, 2^38 − 64 bytes, is the RFC's
  limit on the plaintext. The vectors of 2.6.2 and A.4 (#1 to #3, the one-time key), 2.8.2 (sealed) and A.5
  (opened) are computed from it and must give the published bytes, or the specification does not check; so
  must A.5 with one byte of its tag changed, which must not open. All seven take a few seconds:
  `bazel run //aead:aead.dev`, which evaluates them, ran in about 4 seconds once the crates under it were
  built. Their bytes are those of `src/rfc8439_vectors.rs`; they were also recomputed with a separate Python
  implementation written from the RFC's text (not in this repository), which gave the same. `unseal-seal`
  proves that opening what was sealed, under the same key, nonce and additional data, gives the plaintext
  back.
- `aead/specs/Stream.antt`: facts about `encrypt` of `chacha20/specs/`, proved from its definition: its
  length, each byte as the xor with the key stream, and `encrypt` twice giving the data back.
- `aead/src/aead.rt`: the code of `src/aead.rs` (`check_length`, `poly1305_key`, `tag`, `seal_in_place`,
  `seal`, `open_in_place` and `open`), with contracts. `src/aead.rs` has the same text without the
  contracts between its marks `BEGIN aead/src/aead.rt` and `END aead/src/aead.rt`, and its test
  `aead::proved::text_is_that_of_aead_rt` fails if the two differ by anything but the contracts and the
  header. Change both together.
- `aead/proofs/`: the proofs of the contracts.

| Function | What Rattle proves |
|---|---|
| `check_length(text)` (private) | `Ok` up to `P_MAX`, `TooLong` past it |
| `poly1305_key(key, nonce)` | `result ≡ specs.poly1305_key_gen key nonce`, poly1305_key_gen of 2.6 |
| `tag(key, nonce, aad, ciphertext)` (private) | `result ≡ specs.tag key nonce aad ciphertext`: Poly1305 of `mac_data` under the key of 2.6. The code gives the pieces to the streaming `Poly1305` one by one, and the proof joins them |
| `seal_in_place(key, nonce, aad, buf)` | With a `buf` of at most `P_MAX` bytes: `Ok`, and `buf` is `specs.seal key nonce aad` of what it held. Past that, `TooLong`, and `buf` is left as it was |
| `seal(key, nonce, aad, plaintext)` | With at most `P_MAX` bytes: `Ok` of `specs.seal key nonce aad plaintext`. Past that, `TooLong` |
| `open_in_place(key, nonce, aad, buf)` | Under 16 bytes, `TooShort`; over `P_MAX + 16`, `TooLong`; if `specs.unseal` refuses it (the tag differs), `Forged`; and in those three cases `buf` is left as it was. Otherwise `Ok`, and `buf` is the plaintext that `specs.unseal` gives |
| `open(key, nonce, aad, sealed)` | The same by value: `TooShort`, `TooLong`, `Forged`, or `Ok` of the plaintext |

`seal_in_place` turns a `CounterOverflow` of `chacha20::apply` into `TooLong` with a `map_err`; the proof
shows from `apply`'s contract that after `check_length` that error never comes, so the `map_err` stays as a
guard that is never taken.

Check the proof with:

    cd stack/crypto && bazel build //:aead

`//:aead` stands for `//aead`, and it checks the `chacha20`, `poly1305` and `ct` crates too.
`bazel run //aead:aead.dev` lists each goal and the facts it was given.

What the proof does not say, beyond what the SHA-256 proof leaves out (it is partial, says nothing about
time, and trusts both compilers):

- **Nothing about time.** That `open` takes as long with a wrong tag as with a right one rests on `ct::eq`,
  whose time is not proved either.
- **One nonce, one message** under a key is the caller's rule (RFC 8439, section 4); nothing here can check it.
- **The keys are not wiped**, nor the one-time Poly1305 key or the key stream.
- **The limit on the additional data**, 2^64 − 1 bytes in the RFC, has no check: the code writes its length
  as a `u64`, and on a 64-bit target no slice is longer.
- **`Error`'s `Display` and `Error`** are after the END mark: tested, not proved.

## What is here

| Module | Function | Notes |
|---|---|---|
| `sha2` | `sha256(bytes) -> [u8;32]`, `sha384(bytes) -> [u8;48]`, `sha512(bytes) -> [u8;64]` | FIPS 180-4. SHA-384 is SHA-512 with other starting values and the first 48 bytes |
| `sha2` | `Sha256`, `Sha384`, `Sha512`: `new/update/finish`, `Clone` | Streaming: TLS records and large uploads. A copy taken in the middle reads the digest so far while the original goes on (TLS transcript hash; `Sha384` is the hash of `TLS_AES_256_GCM_SHA384`) |
| `hmac` | `HmacSha256`, `HmacSha384`, `HmacSha512`: `new/update/finish/verify`; `hmac_sha256`, `hmac_sha384`, `hmac_sha512(key, msg)` | RFC 2104: `H((K xor opad) \|\| H((K xor ipad) \|\| m))`. In pieces. `verify` uses `ct::eq` and wants the whole tag |
| `sha1` | `sha1(bytes) -> [u8;20]`, `Sha1`: `new/update/finish`, `Clone` | FIPS 180-4, RFC 3174. **Here only because HOTP and TOTP (RFC 4226, RFC 6238) are HMAC-SHA-1 by default in every authenticator app. Do not use it for anything new:** two messages with one SHA-1 digest can be made, so it must not sign, identify or commit to anything. Use `sha256` |
| `hmac` | `HmacSha1`: `new/update/finish/verify`; `hmac_sha1(key, msg) -> [u8;20]` | RFC 2104 with SHA-1, checked against RFC 2202. For one-time codes only, like `sha1`. HMAC does not need collision resistance, so the known attacks on SHA-1 do not forge a tag, but that is no reason to choose it |
| `hkdf` | `extract`, `expand`, `expand_label` | RFC 5869 and `HKDF-Expand-Label` of TLS 1.3 (RFC 9846, 7.1). An error, not a panic, for a bad length, label or context |
| `pbkdf2` | `pbkdf2_sha256(password, salt, iterations, out)` | RFC 8018, 5.2, any output length. Checked against RFC 7914's vectors. SCRAM's `Hi` and the `auth` crate's password hashes |
| `ct` | `eq(a, b) -> bool` | Constant-time equality, the one function a crypto library gets wrong most often (timing leaks) |
| `chacha20` | `block`, `apply` | RFC 8439 sections 2.1 to 2.4; the counter never wraps |
| `poly1305` | `mac`, `Poly1305` | RFC 8439 section 2.5; limbs mod 2^130 - 5 |
| `aead` | `seal`, `open`, `seal_in_place`, `open_in_place` | RFC 8439 section 2.8; the tag is checked before anything is decrypted |
| `aes` | `Aes::new_128`, `Aes::new_256`, `encrypt_block`, `encrypt_blocks` | FIPS 197, encryption only. Bitsliced, so no table is read at a secret index; works on 4 blocks at a time |
| `ghash` | `GHash`: `new`, `update_block`, `update_padded`, `finish` | SP 800-38D section 6.4. A carry-less multiply made of integer multiplications, no table |
| `gcm` | `Aes128Gcm`, `Aes256Gcm`: `new`, `seal`, `open`, `seal_in_place`, `open_in_place` | SP 800-38D with a 12-byte nonce and a 16-byte tag; the same errors as `aead`; the tag is checked before anything is decrypted |
| `random` | `fill(buf)`, `array::<N>()` | Bytes from the kernel's generator, all of them or an error: never a short fill, never a fallback. Unix and Windows |
| `x25519` | `public_key(secret)`, `shared_secret(secret, peer) -> Result` | RFC 7748; limbs mod 2^255 - 19; an error if the result is all zeros (RFC 9846 section 7.4.2). The raw `x25519(k, u)` is private on purpose |
| `p256` | `SigningKey::from_bytes -> Result`, `public_key()`, `sign(message) -> Signature`; `Signature::to_bytes`, `to_der`, `from_bytes`, `from_der`; `VerifyingKey::from_bytes`, `verify` | ECDSA on P-256 with SHA-256 (FIPS 186-5), nonce by RFC 6979; strict DER and point checks when reading |
| `rsa` | `PublicKey::from_components(modulus, exponent) -> Result`; `verify_pkcs1_v15(key, hash, message, signature)`, `verify_pss(key, hash, salt_len, message, signature)` | RSA **verification only** (RFC 8017), 2048 to 4096 bits, SHA-256/384/512. Public data: plain code, not constant time (see its module doc). PKCS#1 v1.5 builds the whole encoded message and compares bytes; it never parses the padding. No function panics on any input |
| `p384` | `VerifyingKey::from_bytes(04 \|\| x \|\| y) -> Result`, `verify(hash, message, der_signature)` | ECDSA on P-384 with SHA-256, SHA-384 or SHA-512, **verification only**. Public data: plain code, not constant time. Strict DER, on-curve check, `r` and `s` in `1..n`. No function panics on any input |
| `ecdh_p256` | `SecretKey::generate`, `from_bytes`, `public_key() -> [u8;65]`, `shared_secret(peer) -> Result<[u8;32]>` | ECDH on P-256 for the `secp256r1` key share of TLS 1.3 (RFC 9846 sections 4.3.8.2 and 7.4.2): the peer's point is checked (form, range, curve), and a zero secret is refused |
| `mont` | (private) | Montgomery arithmetic mod a 256-bit prime, four 64-bit limbs; used by `p256` for the field and the scalars |

## Status and what the tests show

The tests are in a `mod tests` at the bottom of each source file in `src/`.
Run them with `stack/test.sh crypto`. They check:

- the vectors of FIPS 180-4 and RFC 3174 for SHA-1 (including one million times `a`), the digests of every length from 0 to 200
  bytes, the pieces of many sizes, and the seven cases of RFC 2202 for HMAC-SHA-1 with keys and messages at the borders of its block;
- FIPS 180-4 vectors (SHA-256, SHA-384, SHA-512, including one million times `a`)
  and the digests of every message length from 0 to 200
  bytes, in pieces of many sizes (from Python's `hashlib`);
- all seven cases of RFC 4231 for HMAC-SHA-256, HMAC-SHA-384 and HMAC-SHA-512, and
  keys and messages at the borders of the 64-byte and the 128-byte block;
- the SHA-256 cases (1 to 3) of RFC 5869, appendix A, and the 255-block limit;
- the key schedule of RFC 8448, section 3, through `expand_label`, and the bytes
  of the `HkdfLabel` it builds.

A pass means the code is correct on these vectors, not that it is proved
correct. `stack/controls.py` plants a realistic bug for each guard (a wrong
counter byte in HKDF, the two pads swapped, a tag cut short in `verify`, a wrong
limit) and checks that the tests catch it.

Outside the committed tests, the same code was compared with Python's `hmac` and
`hashlib` on random cases and run on Wycheproof's `hmac_sha256_test.json` and
`hkdf_sha256_test.json`. Those files are not in this repository.

## RSA verification (RFC 8017)

For certificate checking in a TLS client (`rfcs/0000-https.md`), where the keys of the
certificates are public and so are the signatures. **Verification only**: no private-key
operation, no key generation, no encryption.

- **Timing: not a goal.** Everything it reads is public, so the code is the plain reading of the
  RFC (Montgomery products with a loop on the bits of the public exponent). Do not use it with a
  secret key; it has none.
- **Keys:** an odd modulus of 2048 to 4096 bits and an odd exponent from 3 to 2^32 - 1. A modulus
  that is not a whole number of bytes long works (the PSS encoding depends on that).
- **PKCS#1 v1.5** builds the encoded message that the message should give and compares all of it.
  The padding is never parsed, so the loose-parser forgeries (a short run of `FF`, bytes after the
  `DigestInfo`, a BER length, a missing NULL) can not pass. Wycheproof's one `acceptable` case,
  the `DigestInfo` without its NULL, is refused on purpose.
- **PSS** with MGF1 over the same hash, the trailer `BC` and the salt length the caller names.
- **SHA-1 and MD5 are not offered** (`Hash` has no variant for them; `sha1` is in the crate for one-time codes only).
- **Tests.** `testdata/wycheproof/` holds a small part of Wycheproof (`rsa_signature_{2048_sha256,
  3072_sha384,4096_sha512}`, `rsa_pss_{2048_sha256_mgf1_32,2048_sha384_mgf1_48,4096_sha512_mgf1_64}`):
  every acceptable case and the first three cases of each result and set of flags, with the commit,
  the license (Apache-2.0) and what was changed in the header of each file. `wycheproof.py` makes
  them from the JSON, and with `--all OUT` writes every case of all RSA files for the ignored test
  `the_whole_wycheproof_files_pass` (2,330 PKCS#1 and 785 PSS cases, all pass).
  `testdata/rsa_made.txt` (made by `make_rsa_vectors.py` with a fixed seed and Python's `hashlib`)
  has keys that Wycheproof lacks: 2049, 2055 and 4093 bits, the exponents 3, 17 and 2^32 - 1, signatures
  under each hash with several salts, a Bleichenbacher forgery for the exponent 3, and PSS
  encodings with one bit too many. The private keys it used are thrown away.

## ECDSA P-384 verification (FIPS 186-5)

Verification only, for the certificates of public CAs (26 of the 59 CA keys in the chains we
measured are P-384) and for `ecdsa_secp384r1_sha384` in TLS 1.3. Public data: the module doc says
that the code is not constant time and must not hold a secret. `p256` is the module with that care.

- Six 64-bit limbs, Montgomery products (CIOS) written for reading; Jacobian points; one pass over
  both scalars (Shamir's trick); every special case of the addition has a branch.
- The key must be `04 || x || y` of a point on the curve. The signature must be strict DER, with
  `r` and `s` in `1..n`. `(r, s)` and `(r, n - s)` both verify (ECDSA is malleable).
- **Tests.** `testdata/wycheproof/ecdsa_p384.txt`: the first three cases of each result and set of
  flags of `ecdsa_secp384r1_{sha256,sha384,sha512}` (commit and license in its header, 473 cases).
  With `wycheproof.py --all` all 1,518 cases of the three files were run (ignored test
  `the_whole_wycheproof_p384_files_pass`) and pass. `testdata/p384_made.txt` (`make_p384_vectors.py`,
  Python's own arithmetic) has four keys, signatures under three hashes and the `n - s` forms.

## ChaCha20-Poly1305 (RFC 8439)

Step 3 of [the HTTPS plan](../../rfcs/0000-https.md): the cipher that TLS 1.3
will use first. Plain Rust, `std` only, no `unsafe`. The ChaCha20 and Poly1305 parts are
proved (see [ChaCha20 is proved](#chacha20-is-proved) and [Poly1305 is proved](#poly1305-is-proved)),
and so is the AEAD construction that joins them (sections 2.6 and 2.8; see
[The AEAD of ChaCha20-Poly1305 is proved](#the-aead-of-chacha20-poly1305-is-proved)).

- **Timing.** No branch and no table lookup depends on a key, a plaintext or a
  tag: the cipher is add, rotate and xor, and Poly1305 is multiplications and
  masks. The last reduction of Poly1305 selects with a mask, not an `if`. But
  nothing checks this on the compiled code. The compiler may turn a mask into a
  branch (it is allowed to), and 64-bit multiplication is constant time on
  current x86-64 and 64-bit Arm cores because of the processor, not because of
  this code. Rattle cannot state timing properties yet (the plan says so). Keys
  and the one-time Poly1305 key are not wiped from memory.
- **Nonce.** The caller must never use one nonce twice under one key; this code
  cannot see it. TLS 1.3 builds the nonce from a record counter.
- **Counter.** One key and nonce cover at most 2^32 blocks. `chacha20::apply`
  returns an error before changing anything if the data would need more; the
  counter never wraps. In the AEAD that makes the longest message 2^38 - 64
  bytes, the RFC's limit, an error for `seal` and `open`.
- **Misuse.** `open` and `open_in_place` check the tag with `ct::eq` before they
  decrypt. If it does not match, the buffer is exactly as it was: no plaintext
  of a forged message is ever visible. A Poly1305 key is made fresh for each
  message from block 0 of the cipher.
- **Poly1305.** Five limbs of 26 bits; the module doc says why no sum or
  product can reach 2^64, and `mul`, `carry` and `freeze` are small separate
  functions, each proved equal to arithmetic mod 2^130 - 5. Poly1305 is proved
  equal to RFC 8439, section 2.5 (see [Poly1305 is proved](#poly1305-is-proved)).

### Tests

`stack/test.sh crypto` runs every vector of RFC 8439 (quarter round alone and
in a state, block function with its states, stream, Poly1305 with the edge
cases of appendix A.3, key generation, AEAD of 2.8.2 and A.5), messages of
every length from 0 to 300 sealed and opened (also in place), every single
flipped bit of the tag, ciphertext, additional data, nonce and key refused, the
length and counter limits, and 3000 random Poly1305 inputs against a plain
big-number implementation written in the test. Each test that matters has a
planted bug in `stack/controls.py`.

Another implementation, on request (not part of the normal run). With the
`openssl` command line (3.x) and the test binary that `test.sh` builds:

    python3 stack/crypto/outside.py 3000 7 > cases.txt
    RATTLE_CRYPTO_CASES=cases.txt $STACK_OUT/crypto-tests --ignored

`outside.py` makes the cases with OpenSSL's own ChaCha20 and Poly1305, joined by
the construction of RFC 8439 section 2.8, so the result does not come from this
crate. What was run for this change: 3000 valid cases (0 to 16 KiB, additional
data of 0 to 100 bytes) and 750 copies with one flipped bit; all agree. The
vectors in `src/rfc8439_vectors.rs` were compared with the text of RFC 8439,
field by field, and run through OpenSSL the same way.
Wycheproof's `chacha20_poly1305_test.json` was not run.

### Speed

`seal_in_place` of a 16 KiB record, built with `rustc -O`, on one core of an
AMD EPYC 9B45: about 630 MiB/s, 25 microseconds a record. ChaCha20 alone about
800 MiB/s and Poly1305 alone about 2250 MiB/s. It is plain scalar code, no
SIMD; that is enough for now and can be improved later.

## AES-GCM (SP 800-38D)

`Aes128Gcm` and `Aes256Gcm` are the ciphers of `TLS_AES_128_GCM_SHA256` and `TLS_AES_256_GCM_SHA384`
(RFC 9846 appendix B.4). Plain Rust, `std` only, no `unsafe`, no `core::arch`, no assembly: the same
code builds with rustc and with the Rattle compiler. The API has the shape of `aead` (`seal`, `open`
and the `_in_place` variants, the same `Error`), except that the key is expanded once, in `new`. Only
the 12-byte nonce and the 16-byte tag exist: other sizes are a source of mistakes and TLS needs
neither. AES-192 is not offered.

- **The cipher.** `aes` is bitsliced in the way of BearSSL's `aes_ct64`: the state of 4 blocks is 8
  words of 64 bits, and every step is AND, XOR and shifts on whole words. SubBytes is the inverse in
  GF(2^8) as `x^254` plus the affine map, straight from FIPS 197, not the shortest circuit known.
  The key schedule uses the same code.
- **The hash.** `ghash` has the carry-less multiply of BearSSL's `ghash_ctmul64`: a 64-bit integer
  product of values that keep every 4th bit cannot carry into a bit that is used. Karatsuba makes a
  128-bit product of 3 of those, and the high half of each comes from the product of the bit-reversed
  values.
- **Written from the standards.** FIPS 197, SP 800-38D and the two designs above, not copied from
  any code. The module docs give the argument for each step.
- **Lengths.** A message is at most 2^36 - 32 bytes, so the counter never wraps (`MAX_PLAINTEXT`); the
  additional data is below 2^61 bytes. More is `Error::TooLong`.
- **Nonce.** It must be different for every message under one key; nothing here can check it. A repeat
  gives away the hash key. TLS 1.3 builds it from the record counter.
- **Timing.** Constant-time **by construction, not measured**: no table is read at an index that
  depends on a key or data, and no branch depends on them (the only branches are on lengths and
  public round counts). **Nothing checks this by machine**: the compiler could turn a mask into a
  branch, and constant-time 64-bit multiplication is a property of today's processors. **No outside
  review yet.** The keys are not wiped from memory.

### Tests

`stack/test.sh crypto` runs the block cipher against FIPS 197 appendix B and C.1 and C.3 and its key
schedule against appendix A; every one of the 256 S-box values; four blocks at once against a plain
byte-wise AES written in the test, on random keys of both sizes; the carry-less product against
shift and XOR (with the edge values that are worst for the carry argument); the field product against
algorithm 1 of SP 800-38D on 2000 random pairs and for every single bit of the high half; the GCM
spec's test cases 1 to 4 and 13 to 16 (the ones with a 12-byte IV); Wycheproof's `aes_gcm_test.json`
(`src/wycheproof_aes_gcm.txt`: 133 cases, 79 valid and 54 invalid, all agree); every length from 0 to
300 in both sizes; 70,000 bytes against counter mode written out one block at a time; every single
flipped bit of the tag, ciphertext, additional data, nonce and key refused, with the buffer left
alone; and tags that are cut, zeroed or wrong in one byte. Each guard has a planted bug in
`stack/controls.py`.

The Wycheproof file keeps the cases with a 12-byte IV and a 128- or 256-bit key. It leaves out the
other 183: IV sizes of 0, 8, 16, 32, 48, 64, 80, 120, 128, 160, 256, 512, 1024 and 2056 bits (the API
takes a 12-byte nonce, as TLS 1.3 needs) and the 192-bit key (not offered). The header of the file names
the source, the commit and the license.

Another implementation, on request, with the Python package `cryptography` (OpenSSL's AES-GCM):

    python3 stack/crypto/outside.py gcm 600 3 > g.txt
    RATTLE_GCM_CASES=g.txt $STACK_OUT/crypto-tests --ignored gcm::tests::cases

What was run for this change: 600 valid cases (0 to 70,000 bytes, additional data of 0 to 100 bytes, both
key sizes) and 150 copies with one flipped bit; all agree.

### Speed

`seal_in_place` of a 16 KiB record, built with `rustc -O` (opt-level 3), on one core of an AMD EPYC
9B45: AES-128-GCM about 63 MiB/s, AES-256-GCM about 48 MiB/s, and ChaCha20-Poly1305 about 641 MiB/s in
the same run. That is a tenth: the S-box is the plain definition, not a minimal circuit, and
there is no SIMD. A shorter S-box circuit is the first thing to try when this is too slow.

## X25519 (RFC 7748)

Step 4 of [the HTTPS plan](../../rfcs/0000-https.md): the key exchange that TLS
1.3 will use. Plain Rust, `std` only, no `unsafe`. Tested and not proved, and no
outside review. Each side makes a fresh secret of 32 random bytes (the caller
supplies them; the plan's `random` module is step 2), sends `public_key(secret)`,
and gets the same 32 bytes from `shared_secret` with the other's public key.

- **All-zero result.** A peer key of small order makes the result 32 zero bytes
  whatever our secret is. `shared_secret` returns `Error::LowOrderPoint` then:
  RFC 7748 section 6.1 allows the check and RFC 9846 section 7.4.2 requires it
  for TLS. The raw function `x25519(k, u)` is not public, so that no caller can
  skip the check by accident.
- **Decoding.** The scalar is clamped (RFC 7748 section 5). The top bit of `u` is
  ignored. A `u` from p = 2^255 - 19 up to 2^255 - 1 is accepted and reduced, as
  the RFC says implementations MUST. The result is always the one number below p.
- **Arithmetic.** Five limbs of 51 bits, products in `u128`, each step a small
  function (`add`, `sub`, `mul`, `carry`, `reduce`, `freeze`, `invert`, `cswap`).
  The module doc gives the worst case of every sum and why nothing overflows.
- **Timing.** The ladder runs 255 steps with a swap by mask; no branch and no
  index depends on the secret. The one branch on a result, the zero check, has an
  outcome that depends on the peer's key only. **Nothing checks this by
  machine**: the compiler may turn a mask into a branch, and constant-time 64-bit
  multiplication is a property of today's processors. The secret is not wiped
  from memory.

### Tests

`stack/test.sh crypto` runs every vector of RFC 7748 section 5.2 (the two single
cases, 1 and 1,000 iterations) and section 6.1; the ladder against the same
algorithm written with big numbers in the test; each field operation against a
plain big-number implementation on random limbs and on every pair of edge limbs
(limbs of 0, 1, 19, around 2^51 and up to the bound 2^52 - 1), with the exact
bounds of the module doc checked on every output; the final reduction on all
32,768 combinations of edge limbs; `u` from p up to 2^255 - 1; all seven
encodings of the small-order points, with the top bit of `u` clear and set,
refused; two shared secrets with a zero first or last byte, which must not be
refused; the clamp and the top bit of `u`, bit by bit. The 1,000,000-iteration
case of the RFC is an ignored test (`--ignored rfc7748_one_million`, 36 seconds
built with `-O`); it passed. Every planted bug for it is in `stack/controls.py`.

Another implementation, on request, the same way as for the AEAD:

    python3 stack/crypto/outside.py x25519 3000 1 > x.txt   # seed 1; 2 for the second run
    RATTLE_X25519_CASES=x.txt $STACK_OUT/crypto-tests --ignored x25519::tests::cases_from_another

`outside.py` makes the cases with OpenSSL's own `pkey` and `pkeyutl -derive` (3.x
command line, no Python package, no network), so the result does not come from
this crate. The peer is 32 random bytes in 45 percent of the cases, otherwise a
public key made by OpenSSL, runs of 0 and 255, `p + j` (with and without the top
bit), a small-order point (with and without the top bit) or the base point.
OpenSSL refuses a result of all zeros, as `shared_secret` does. What was run for
this change: 6,000 cases in two seeds (3,000 each), 5,345 shared secrets and 655 refused; all agree. Also OpenSSL's own shared secrets for the two pairs with a zero first or last byte that the tests hold.

`python3 stack/crypto/outside.py x25519-wycheproof x25519_test.json > wp.txt`
turns Wycheproof's file (`testvectors_v1` of C2SP/wycheproof, not in this
repository) into the same lines, and the same test runs them. All 518 cases agree:
487 shared secrets and 31 with an all-zero result that `shared_secret` refuses
(Wycheproof marks them "acceptable", since a library may or may not refuse). The
other "acceptable" cases (twists, non-canonical `u`, special keys) are computed as
Wycheproof gives them.

### Speed

One `shared_secret`, built with `rustc -O`, on one core of an AMD EPYC 9B45: about
36 microseconds (27,500 a second). Plain scalar code with a general multiply for
squaring; it can be made faster later and a TLS handshake needs two.

## ECDSA on P-256 (FIPS 186-5, RFC 6979)

Step 5 of [the HTTPS plan](../../rfcs/0000-https.md): the signature of the
`CertificateVerify` message of a TLS 1.3 server (`ecdsa_secp256r1_sha256`, RFC 9846
section 4.2.3), and a verifier for what comes later (client certificates, an HTTPS
client). Plain Rust, `std` only, no `unsafe`. **Tested and not proved**, no outside
review, constant time **by construction and not checked by machine**.

- **Interface.** `SigningKey::from_bytes(&[u8; 32])` refuses 0 and every value from
  `n` up. `public_key()` is the 65 bytes `04 || x || y`; `verifying_key()` is the same
  as a `VerifyingKey`. `sign(message)` hashes with SHA-256 and gives a `Signature` with
  `to_bytes()` (`r || s`, 64 bytes) and `to_der()` (`ECDSA-Sig-Value`, what TLS wants:
  minimal integers, 8 to 72 bytes). `VerifyingKey::from_bytes(&[u8])`,
  `Signature::from_bytes(&[u8; 64])`, `Signature::from_der(&[u8])` and
  `VerifyingKey::verify(message, &signature) -> Result<(), Error>` read and check.
  Reading a key from PEM is step 8.
- **`s` is not normalized** ("low s"). FIPS 186-5 and RFC 9846 section 4.2.3 do not ask
  for it (the rule is Bitcoin's and Ethereum's, against transaction malleability), the
  first vector of RFC 6979 A.2.5 has a high `s`, and the verifier accepts `s` and `n - s`.
- **Refusals** (each has a test that names the case): a public key that is not 65 bytes
  starting with `04`, has a coordinate from `p` up, or is not on the curve; an `r` or `s`
  that is 0 or from `n` up; a signature that is not the one shortest DER form (other tag,
  wrong or long-form length, empty, negative or needlessly padded integer, more than 32
  digits, bytes after it); a signature that does not match. Every point of the curve is
  in the group (prime order, cofactor 1), so nothing else is checked on the key.
- **The verifier may branch on everything**: key, message and signature are public. It
  must not be given a secret. It reuses the multiplication of signing, so it happens to
  be constant time as well, which nothing relies on.
- **Nonce: deterministic, RFC 6979 section 3.2**, with its retry loop (a candidate of
  0 or from `n` up, or one that gives `r = 0` or `s = 0`, is dropped and the next is
  made). The hedged variant of section 3.6 (32 random bytes more in the first two
  HMACs) protects against an attacker who makes the machine sign one message
  repeatedly (fault attacks, power analysis), and falls back to the deterministic
  one when the random source is dead. A TLS 1.3 server never signs one message twice:
  the text it signs holds the transcript hash, which covers its own fresh random and
  key share. So the hedge has nothing to protect here, and the deterministic version
  has the better arguments (no random source at signing time, the RFC's vectors
  apply). **The TLS server should use this one.**
- **Arithmetic.** Montgomery form on four 64-bit limbs, one routine (`mont::Modulus`)
  for the field mod `p` and the scalars mod `n`. Why: the NIST special-form
  reductions would need a separate argument for `p` and none exists for `n`; with
  Montgomery one product routine, always fully reduced values (equal numbers have
  equal limbs) and no division anywhere. The module doc of `mont` argues every
  limb and every bound, as `x25519` does; the constants `R mod m` and `R^2 mod m`
  are computed at compile time, and `n0` is checked there.
- **Group.** Complete addition and doubling for `a = -3` (Renes, Costello, Batina,
  Eurocrypt 2016, algorithms 4 and 6): the same field operations for every pair of
  points, including `P + P`, `P + (-P)` and infinity, so no case depends on the
  secret. A scalar is used in 64 windows of 4 bits; each window does 4 doublings and
  one addition, also when the bits are 0, and chooses its table entry by reading all
  16 and keeping one with a mask.
- **Timing.** No branch and no index depends on the key, the nonce or `s`. The loop
  of the nonce branches on a candidate being out of range (probability about
  `2^-32`) and says only that. **Nothing checks this by machine**: the compiler may
  turn a mask into a branch, 64-bit multiplication is constant time on current x86-64
  and 64-bit Arm cores because of the processor, and the test only counts field
  operations. Key, nonce and intermediate values are not wiped from memory.
- **Not here.** PEM or DER private keys (a pull request of its own), compressed points,
  P-384, a low-s rule, and the AnTT proof.

### Tests

`stack/test.sh crypto` runs: appendix A.2.5 of RFC 6979 (public key, the nonces `k`,
`r` and `s` for "sample" and "test" with SHA-256, and their DER and 64-byte forms);
the nonces after a rejection and for a hash from `n` up (a second implementation of
the RFC, with Python's `hmac`, checked against OpenSSL's deterministic ECDSA);
candidates of 0, `n`, `n + 1` and 2^256 - 1 skipped and an `s` of 0 retried; keys 0,
`n`, `n + 1`, `p - 1` and 2^256 - 1 refused and `1`, `n - 1` accepted (their public
keys are `G` and `-G`); the constants of the curve against `p`'s formula and three
known multiples of `G`; the field and the scalar arithmetic (add, subtract, negate,
Montgomery product, conversions, power, inverse, one reduction, the bytes) against a
plain big-number implementation in the test on random and edge limbs (limbs of 0,
all ones, powers of two and the limbs of the modulus and its neighbors) and in
every pair of edge values, for both moduli; the group law through the complete
formulas (infinity, inverse points, doubling by addition, commutativity,
associativity, points with other coordinates, `n G` the point at infinity) against
the textbook affine rule in big numbers; the windows against a plain double and add
over scalars of every shape and a scalar from `n` up; a check that scalars of every
shape, and every pair of points, cost the same field operations; DER with leading
zero bytes, high bits, the shortest and longest forms and random numbers, against a
second encoder; signatures of 20 keys that verify, with a changed message, `r`, `s` or
key refused, and `n - s` accepted; hashes of 0, 1, `n - 1`, `n`, `n + 1` and 2^256 - 1
signed and verified under the keys `1`, `n - 1` and the RFC's (so that the two
multiples added in `verify` are one point, or a point and its inverse); public keys
that are not points (wrong length or prefix, compressed, a coordinate changed, `x` and
`y` swapped, `x` or `y` equal to `p`, `x + p` of a real point); 25 DER encodings that are
refused, one fault each; `r` and `s` of 0, `n`, `n + 1` and 2^256 - 1 in both forms.
Each guard has a planted bug in `stack/controls.py` that exactly one test catches. A bug
in the arithmetic or the formulas themselves makes many tests fail, so the controls plant
guards and edge cases. **Things no test reaches**: the check for `r = 0` (it needs a
`k` whose point has `x = 0` or `x = n`, and nobody knows one); that the table is read
in full (a lookup by index gives the same answers; only the code and the operation
count speak for it); the check that `y` is below `p` in a public key (it needs a
point of the curve with `y` below 2^224, and none is known: with `y + p` out of range
the equation fails anyway); and the explicit refusal of the point at infinity in
`verify` (the arithmetic refuses it too, because `r` is never 0).

Another implementation, on request (not part of the normal run), with the test
binary that `test.sh` builds and `pip install cryptography` (OpenSSL 3.2 or later):

    python3 stack/crypto/outside.py p256-random 12000 1 > e.txt
    RATTLE_P256_CASES=e.txt RATTLE_P256_SIGNED=signed.txt $STACK_OUT/crypto-tests --ignored p256::tests::cases
    python3 stack/crypto/outside.py p256-verify signed.txt
    python3 stack/crypto/outside.py p256-wycheproof ecdsa_secp256r1_sha256_test.json der > w.txt
    python3 stack/crypto/outside.py p256-wycheproof ecdsa_secp256r1_sha256_p1363_test.json p1363 >> w.txt
    RATTLE_P256_WYCHEPROOF=w.txt $STACK_OUT/crypto-tests --ignored wycheproof

(The two Wycheproof files are in `testvectors_v1` of C2SP/wycheproof.) The run for
this change: 48 000 random keys and messages in four seeds (the keys 1, 2, `n - 1`, `n - 2`,
2^255 and others at the edges, and keys with runs of 0 and 255 bytes; messages of 0
to 5 000 bytes): every public key and every signature is **byte for byte what OpenSSL's
deterministic ECDSA gives**, our verifier accepts OpenSSL's signature with a random nonce
of each case and refuses it with a byte added to the message, and OpenSSL verifies every one
of ours and refuses each with a bit of the message changed. Wycheproof's
`ecdsa_secp256r1_sha256_test.json` (484 cases: 174 valid, 310 invalid; bad encodings, `r`
and `s` out of range, special hashes, modular inverse and arithmetic edge cases) and
`ecdsa_secp256r1_sha256_p1363_test.json` (262 cases: 173 valid, 89 invalid) all agree
with the verifier.

### Speed

One `sign` (a 130-byte message, SHA-256 and the nonce included) built with `rustc -O -C codegen-units=1`, on one
core of an AMD EPYC 9B45 on a machine that was busy (load average about 138 on 64 cores, so these are upper
bounds): about 145 microseconds (7 000 a second); `public_key` (one multiplication by `G`) about 130; `verify`
(two multiplications and an inversion mod `n`) about 280 (3 500 a second); reading a key and a DER signature
about a quarter of a microsecond. An earlier run on a quieter machine gave 110 microseconds for `sign`. With
the default of 16 codegen units one build of the crate was 30 percent slower (about 190 microseconds): how the
functions fall into units changes what is inlined. About 5 300 Montgomery products make one signature (64
windows with 4 doublings and an addition each, the table of 15 points, and two inversions of 256 squarings).
OpenSSL does it several times faster with a comb on a precomputed table and special-form reductions; a TLS
server signs once per handshake, so this is enough for now and can be improved later (a fixed-base table for
`G`, which is no secret, would be the first step).

## ECDH on P-256 (SP 800-56A, RFC 9846)

The `secp256r1` key exchange of TLS 1.3, next to X25519. Plain Rust, `std` only, no `unsafe`. Tested and not proved,
and no outside review. A side makes `SecretKey::generate()` (32 bytes from `random`, kept if they are in `1..n`),
sends `public_key()` (the 65 bytes `04 || x || y` of a key share) and gets 32 bytes from `shared_secret(peer)`: the
x-coordinate of `d * Q`, leading zeros kept.

- **What is refused** (`Error::InvalidPublicKey` for each): any peer key that is not 65 bytes with the first byte
  `04` (so the point at infinity, which SEC 1 writes as `00`, and the compressed and hybrid forms), a coordinate of
  `p` or more, and a point that is not on `y^2 = x^3 - 3x + b`. These are the three checks of RFC 9846 section 4.3.8.2;
  the group has prime order, so no check of the subgroup is needed. The result is refused too if it is the point at
  infinity (cannot happen for a key in `1..n`) or 32 zero bytes (`Error::ZeroSharedSecret`). That second rule is
  stricter than the primitive: a point with x = 0 is a legal result of ECDH, and Wycheproof's `valid` case 3 has it
  (`EdgeCaseSharedSecret`); the test expects the refusal for it.
- **Arithmetic.** The field is the Montgomery arithmetic of `mont` and the points are those of `p256`, with the
  complete formulas of Renes, Costello and Batina (no exceptional case, so nothing to branch on). I read `mont.rs`
  and the point code for what a secret could change: every `mont` function runs the same operations for every value
  (masks and selects, a branch only on the public exponent of `pow` and in the constructor), and the point formulas are
  one fixed list of field operations. So the field code is reused as it is. The loop that multiplies by the secret is
  written out in `ecdh_p256.rs`: 64 windows of 4 bits from the top, each with 4 doublings and one addition, also for
  zero bits, and the table entry is chosen by looking at all 16 and keeping one with a mask. A test counts the field
  operations and requires the same number for scalars of every shape. **Nothing checks timing by machine**: the
  compiler may turn a mask into a branch, and constant-time 64-bit multiplication is a property of today's
  processors. The secret is not wiped from memory.
- **Visibility.** `p256.rs` only changed in what it shows to the crate (`Fe`, `Point` and their functions are
  `pub(crate)`, and so is the operation counter of the tests); no line of its code changed.

### Tests

`stack/test.sh crypto` runs 357 cases of Wycheproof (`ecdh_secp256r1_ecpoint_test.json`, all 355, and the 2 cases of
`ecdh_secp256r1_test.json` whose public key is a point with a modified coordinate and not an ASN.1 fault: 329 `valid`
with the secret of the file, 1 `valid` whose secret is all zero and is refused, 26 `invalid` and 1 `acceptable`, a
compressed point, refused), the 25 P-256 vectors of NIST's CAVP ECC CDH primitive test (our key has the public key
`QIUT`, and the secret with `QCAVS` is `ZIUT`), and 50 pairs of keys that OpenSSL made. Each vector file carries its
source, commit or hash and license in its header (`src/ecdh_p256_vectors.rs`). Not run: the other 610 cases of
`ecdh_secp256r1_test.json`, which test an ASN.1 reader that this module does not have (public keys in an X.509
`SubjectPublicKeyInfo`, curves given as parameters, bad lengths); 346 of them have a point and a key that the other file
has. Other tests: the public key against the ECDSA code's for the keys 1, 2, 255, `n - 1`, 2^255 and random ones; both
sides of random pairs; every form of a bad key share; a coordinate of `p` or more (a point with x = 5 and `x + p`, a
point with y = 5 and `y + p`); points off the curve; the zero secret (the point with x = 0 and the key 1); the
multiplication by `n` (the point at infinity); the key range; `generate` with a source of bad, failing and dead
candidates; and the count of field operations. Every guard has a planted bug in `stack/controls.py`.

Another implementation, on request. `openssl` cannot be started from a test (Rattle's `std` has no
`process::Command`), so a script makes the cases and the test reads them:

    python3 stack/crypto/outside_ecdh.py 500 > cases.txt     # says why and writes nothing if there is no openssl
    RATTLE_P256_ECDH_CASES=cases.txt $STACK_OUT/crypto-tests ecdh_p256::tests::openssl_cases_from_a_new_run --nocapture

Without the variable that test prints "skipped" and the reason, and passes.

## Next

A specification in AnTT and a proof that this code equals it come later, as the
plan says (`rfcs/0000-https.md`, steps 1 and 10). Until then the word for this
crate is "tested", except for SHA-256, SHA-384, SHA-512, HMAC-SHA-256, HKDF-SHA-256, PBKDF2-HMAC-SHA-256,
ChaCha20, Poly1305, the result of `ct::eq` and the AEAD of ChaCha20-Poly1305, which are proved (see above).

## Random bytes

Step 2 of [the HTTPS plan](../../rfcs/0000-https.md) (issue 242): `random::fill(&mut buf)` fills the buffer from
the operating system or returns an `Error`. `random::array::<N>()` is the same for a new array. Plain Rust, `std`
only, no `unsafe`, and no dependency but [`foreign`](../foreign/README.md) (a crate of this stack, used on Windows). The module doc has the reasoning; in short:

- **Source.** On every Unix (Linux and macOS) the character device `/dev/urandom`, opened and closed in each call
  (no descriptor kept). Stable `std` has no call for the kernel's generator, and the crate has no `unsafe` and no
  outside dependency to make one. On Windows (8 or later, by the page) `ProcessPrng` of `bcryptprimitives.dll`, one call that fills
  the whole buffer, an empty buffer being `Ok` with no call and a result of 0 being `Error::Read(Other)`; the
  declaration and its one `unsafe` block are in `foreign`, so this crate stays free of `unsafe`. On any other system
  `fill` returns `Error::Unsupported` and nothing else: no clock, no counter, no `RandomState`. The Rattle compiler's
  `std` has what a later port needs: `os::linux::getrandom` and, for the Windows target, `ProcessPrng` in
  `os/windows/bcryptprimitives.rt`.
- **A read can be short or interrupted.** `random(4)`: a read of more than 256 bytes "may return less than the
  requested number of bytes or fail with the error EINTR", and one read gives at most 32 MB. So the loop reads
  until the buffer is full, tries again after `Interrupted`, and treats a read of zero bytes as `Error::EndOfFile`.
  Any other error is `Error::Read`, a reader that claims more bytes than there was room for is refused, and a file
  that is not a character device is `Error::NotADevice` (a regular file at that path is not random).
- **On any error `buf` is all zeros**, so that a caller who ignores the `Result` gets a value that shows, not half
  random bytes. Do not rely on it; check the `Result`.
- **Not covered.** Early boot on Linux (`random(4)`: "/dev/urandom may return data prior to the entropy pool being
  initialized"; `getrandom(2)` waits for it, which the port will use). Whether the kernel's bytes are random. A
  virtual machine restored from a snapshot. Nothing is proved.

`stack/test.sh crypto` tests the loop with a reader that gives scripted short reads, interruptions, errors,
a lie and the end of the file, and the device code with `/dev/zero` (a device that gives zeros), `/dev/null`
(ends at once), a regular file, a directory and a missing path. Against the real device it checks 13 sizes from 0
to 70,000 bytes (every 4 KiB must hold a nonzero byte), two fills that differ, and one fill of 33 MiB, which takes
at least two reads of the kernel, with about half of the bits set. That last check finds a broken source (zeros, a
pattern), nothing finer. The same real-source test runs on Windows (`stack\test.ps1 crypto foreign`). The Windows
rule (one call, none for an empty buffer, zeros after a no) is tested on every system with a stand-in for the call, and
the test of the case without a source only runs where there is none (neither Unix nor Windows).

## Next

A specification in AnTT and a proof that this code equals it come later, as the
plan says (`rfcs/0000-https.md`, steps 1 and 10). Until then the word for this
crate is "tested".
