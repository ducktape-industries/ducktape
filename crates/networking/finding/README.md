# finding

How a network is found by its link, and how a device tells it from a look-alike.
No I/O: halo's introducer serves it, a node hands its card in by it, and an app
looks a network up by it.

A network's id is its name and the first four bytes of its first block's digest
(`ducklink::ChainId`). A laptop makes another network with the same id in
minutes, so an id finds a network and proves nothing. Three things prove one:

- **`Founding`**, what the first block is the digest of. Nobody makes another that
  digests to the same 32 bytes. Since protocol version `Rooted` it names the
  computers the network began with; the first block of an older network names
  none.
- **`Card`**, signed by one computer of the network: its founding, the computers
  that run it now with a certificate of theirs, whether anyone may join, and its
  coordinators. It names no address. `Signed::read` says that it holds together,
  never that its computers are the network's.
- **`GoesBy`**, what a device goes by: the whole digest and the digest of a set of
  computers it has reason to trust, from an invitation or from having been there.
  A card opens only where it names that set, or where each change since was signed
  by the computers before it (`light::Trust::accept`). A device that holds the id
  alone takes the set the introducer names, and nothing it signs there counts on
  the real network, since it signs over a block those computers finalized. `Sought`
  is which of the two a device has: a link says it (`ducklink::NetworkLink`), and a
  device that has been there says `Known::goes_by`. A computer of the network that a
  device reached by itself answers it as an introducer does (`Found`), and the device
  takes that answer by the same rule (`Sought::opened`), but only where the card is that
  computer's own (`Sought::opened_by`): anybody can pass on a card of the network. An
  introducer names the computer by its card, so there the two are one.

`Registry` is what an introducer knows. A network registers itself by the
computers its first block names and keeps its place by following each change on
from the set held, so computers that left it cannot sign a false history back in.
One whose first block names no computers is entered by the introducer's operator
(`enter`), as is one whose computers were all replaced in one step. Two networks
with one id are both kept, by their whole digests; the id opens the one entered
last, else the one that came first. It keeps as many that registered themselves as
its operator says, beside those entered: past that many a new one takes the place of
the last that came, connected or not, so whoever floods an introducer drives out its
own and nobody who came before. A place is as large for each (`MOST_KEPT`), and a
network that outgrows it forgets its own earliest sets, never another's, so nobody
grows an introducer past what its operator gave it. With no such places it takes
nothing but the networks entered.

A network goes in two ways. Any computer that runs it has it forgotten (`forget`),
proven by the link it asks over and, where it came since, by the steps to the set
that names it, however many asks those take. And one none of whose computers was connected for 90 days (`abi::role::halo::REMEMBERED_DAYS`)
goes on the next (`dawns`), since a network can vanish without a word; only a
card that stands renews it, so a stranger's cannot. An entered network goes in the
same two ways, and is entered again.

A browser links to a computer by WebRTC, whose two ends each hand the other a
description of itself: the offer and its answer. The page signs its offer with the
key in the link it was opened by, for the one network it names (`Offered`), so that
a computer can tell for whom it answers. A page speaks to no introducer itself: a
node that has a web address asks one for it (`Ask::Meet`). The introducer brings the
offer to the computer (`Ask::Offered`) and its answer back (`Met`), signed over both
by the computer the card names, so whoever passes them on can put neither in the
place of another. Over the stream of `Offered` it then tells the computer each
address the browser calls it from (`Ask::Seen`) until the computer ends the stream.
Nothing else of the two goes by an introducer: it answers none of those calls and
passes none on. A computer from before `Offered` ends the stream with no answer,
which the introducer says as `Unheard`.

`Ask` and `Answer` are what crosses the wire, each in an `abi::open::Open`, so a
later ask is one an older introducer answers `Unread`. Tag 0 of `Ask` is spent: cores
before a network could choose to be found registered every one with it by themselves,
and an introducer reads it as no ask it knows.
