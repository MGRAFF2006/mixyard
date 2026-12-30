# Live effects

Every source and every output can have effects: input gain, low cut, gate,
five-band equalizer, compressor, delay and limiter. You hear a change at once,
nothing has to be installed, and turning a knob or switching a stage makes no
click. Put them on a microphone to process your voice in every mix, on an
application's source to process only that application, or on an output to
process what you hear there.

## In the web UI

Click **Effects** on a channel and choose a starting point:

| Preset | For |
| --- | --- |
| Clear voice | Calls: easy to understand, even volume, noise turned down between words |
| Quiet room | A good microphone in a quiet room: natural, only rumble and peaks tamed |
| Podcast | Recordings: full, close and even |
| Night | Listening quietly: soft parts louder, loud parts and bass softer |
| Clear speech | Listening: voices stand out from music and effects |
| Loudness guard | Listening: holds everything at −12 dB, changes nothing below that |

For a microphone, first press **Set gain from my voice** and speak as you
would in a call, then **Measure my room** and stay silent. The first sets the
input gain so that your voice peaks near −10 dB, the second sets the gate a few
dB above the noise of your room. Changing the gain later moves the gate along.
Neither is lost when you choose another preset.

The meters show what each stage gets and how far it turns down. The white
lines in the gate's and the compressor's meter are their thresholds and can be
dragged. The switch above the stages turns all effects off and on to compare.

## On the command line

```sh
mixyard effects presets                      # presets, and every parameter with its range
mixyard effects preset mic clear-voice
mixyard effects set mic input_gain 6 gate_threshold -45
mixyard effects levels mic 5                 # speak or stay silent for 5 seconds
mixyard effects off mic                      # compare; `on` brings them back
mixyard effects remove mic
```

Unlike the panel, `set` changes only what you name: after another input gain, set
the gate's threshold too. The channel is the source's or output's name. Everything is JSON
([CLI guide](cli.md)). Effects belong to the engine's own profile: they are
saved with it and survive a restart, and `mixyard apply` leaves them alone.

## What the stages do

The order is fixed: input gain, low cut, gate, equalizer, compressor, delay,
limiter. The left and right channel are always treated alike, so the stereo
image stays where it is.

- **Input gain:** −24 to +36 dB.
- **Low cut:** 24 dB per octave (Butterworth), 20 to 500 Hz.
- **Gate:** below the threshold the level falls `ratio` times as fast, by at
  most the set reduction. A ratio of 2 is a gentle expander, 10 or more a
  gate. It opens at the threshold and closes 3 dB below it after the hold
  time, so it does not flutter.
- **Equalizer:** low shelf, three bells, high shelf, ±18 dB each. In the
  curve, drag a point; the mouse wheel on a point changes how wide it reaches.
  With the keyboard: arrow keys, Page Up and Page Down, Home for 0 dB.
- **Compressor:** feed-forward, on sample peaks, with an optional soft knee and
  make-up gain.
- **Delay:** 1 ms to 1 s. At 100 % delayed it only holds the sound back, to
  match a camera, say. At 50 % the original and the delayed sound are both at
  full level, and repeats make an echo.
- **Limiter:** looks 1.5 ms ahead and adds that much latency while it is on. No
  sample passes the ceiling. Peaks between samples can lie slightly above it.

With the effects off, or on with every stage off, the output is a bit-exact
copy of the input, without added latency. The limiter's look-ahead and the
delay you set are the only latency the effects ever add.

A source is muted after its effects. With a delay on it, unmuting lets out what
was said during the last delay time.

## Limits

- Adding the first effects to a source, or removing them, takes the source out
  of its mixes for a moment, with a fade. On an output there is no fade yet, so
  a short gap can be heard. Everything after that is seamless.
- One set of effects per channel. **Add another filter** puts noise reduction,
  a plain gain or a bleep before or after them.
- LV2 plugins cannot be used: their host is not real-time safe yet
  ([#177](https://github.com/MGRAFF2006/mixyard/issues/177)).

## How it is built and tested

[`src/dsp/rack.rs`](../src/dsp/rack.rs) has the signal processing; the engine
runs one `pw_filter` per channel with effects. [`tests/dsp_rack.rs`](../tests/dsp_rack.rs)
measures the curves, the static laws, the limiter's ceiling, clicks for every
parameter and heap use. Case 23 of the
[audio suite](../tests/linux-audio/README.md) measures the same in what a mix
plays through PipeWire.

It does not use the older [`LiveChain`](dsp-live.md): that one fixes its
parameters when it is compiled, treats the channels separately and has no
look-ahead.
