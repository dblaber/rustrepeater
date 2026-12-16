# Legal and regulatory responsibility

Short version, in the README: this project drives a radio transmitter and the
rules are yours to know. This page is the full statement.

## What you are responsible for

What you may transmit is decided by the regulator of the country you operate in
— which frequencies, how much power, what duty cycle, and whether you need a
licence at all. In the US that can mean FCC Part 15 for unlicensed operation or
an amateur-radio licence; in the EU, ETSI rules such as EN 300 220 and the
868 MHz duty-cycle limits; everywhere else, your national regulator's rules.
**Following them is your responsibility, not this project's.**

The presets and example configs here describe the **US** band plan, measured on
a bench there; they are starting points, not compliance. Nothing in this software
checks, caps or validates your frequency, power or duty cycle against anyone's
rules — a slot configured on a frequency your regulator does not allow transmits
exactly as configured, and so does a repeater forwarding other people's traffic
on it.

You are responsible for the hardware you attach (over-driving a module, or
fitting an antenna or amplifier outside its rating, can damage it and break the
rules), for what your station puts on the air, and for any interference it causes.

## What the software does about it

Nothing, by design — and that is a decision worth stating rather than implying:

* No frequency, power or duty-cycle rule is enforced in code, because a rule
  enforced for one country's band plan is a wrong answer in another's, and a
  silent refusal to transmit is worse than none: it reads as a broken radio
  ([`low-level-radio.md`](low-level-radio.md) is full of cases where the symptom
  and the cause are unrelated).
* Duty cycle is the one thing the daemon *measures* rather than allows:
  `[duty] budget_pct` is a per-slot time-on-air budget that refuses a transmit
  past it. It is a technical guard against a runaway loop, **not** a
  regulatory feature, and it is off the table as compliance cover.
* The paths that transmit nothing are the ones to start on: `backend = "sim"`
  exercises the whole stack with no RF at all, and `monitor` and `survey`
  receive without ever keying the transmitter.

## Warranty and liability

The licences state that the software comes **"as is", without any warranty**, and
limit the authors' liability to their terms; a licence covers the code, never the
air. The authors and contributors accept **no liability** for any claim, damage or
other liability arising from the use of this software or the hardware it drives,
and nothing here is legal advice.

If you are not sure whether an operation is legal where you are, do not transmit
until you have confirmed it.

## Content on the air

A repeater forwards other people's traffic. What that means for you — for the
channels you arm, for the keys you hold, for what a node carrying your identity
relays — is yours to decide and yours to answer for. The same applies to your
own identity: a MeshCore advert or a Meshtastic node-info packet is a name you
chose, signed with a key only you hold, and peers display it as yours.

The licences, and what redistributing this program obliges you to do, are in
[`third-party-licenses.md`](third-party-licenses.md).
