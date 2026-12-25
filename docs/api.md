# REST API

MagicDAB answers scripts and other programs at `/api/v1/` in JSON: the
receiver's state and signal, the multiplex and its stations (DLS, slides,
logos), TII, tuning, the sources of the channels, and monitoring of every
station's loudness and errors.

The full description is at `/api/v1/openapi.json`. **Settings > API > Swagger
UI** (`/api-docs.html`) shows it with every field and tries the calls.

## Tokens

Every call needs a token. Make one in **Settings > API** with a name and a
level:

| Level | May |
| --- | --- |
| Read | state, signal, TII, channels, multiplex, stations, slides, logos, monitoring |
| Read and tune | also tune the main receiver, choose its station, start and stop a scan |
| Full | also feed channels from EDI/ETI streams or recordings (`/sources`) |

The secret (`mdab_…`) is shown once, when the token is made; MagicDAB keeps
only its SHA-256 (`data/api-tokens.json`). The list shows when and from where
each token was last used; deleting a token ends its access at once.

```sh
curl -H "Authorization: Bearer mdab_…" http://radio.local:3222/api/v1/status
```

**Settings > API > Read without a token** (off by default) opens the reading
to anyone who knows the address: state, signal, TII, channels, multiplex,
stations, slides, logos and monitoring. Tuning, scans and the sources still
need a token. On a private server (Settings > Access, "public server" off)
the switch does nothing: its gate shows nothing without a password.

A token of the level "Read and tune" tunes only to the channels listeners
may tune (Settings > Access), as a listener with the tuning password; an
admin token to every channel.

Limits: at most 10 calls a second for each token and each address (more:
429), and at most 4 calls waiting for the receiver at once (more: 503, try
again a moment later), so that a script cannot take the sound from the
listeners. Answers of the whole multiplex (`/status`, `/services`,
`/ensemble`, `/monitor`, `/metrics` and the like) are the same for a second.
Refused calls are in the log, at most once a minute for an address.

The program in front of an embedded MagicDAB may use its proxy secret
instead (`X-MagicDAB-Proxy-Token`, [embedding.md](embedding.md)).

## Endpoints

| | |
| --- | --- |
| `GET /status` | version, uptime, channel, input device, ensemble, main station, listeners, scan, signal |
| `GET /signal` | sync, SNR, frequency offset, FIC errors, gain, RF level |
| `GET /tii` | TII codes heard, with the transmitters the list knows |
| `GET /channels` | the channels and where each comes from (tuner, edi, eti, file) |
| `POST /tune` | `{"channel": "11D", "sid": "4C7E"}`: tune the main receiver, choose its station |
| `POST /scan` | `{"action": "start"}` or `"stop"`; the choices of the scanner's page: `"mode"` (`"fast"`, `"normal"`, `"precise"`: 4, 8 or 16 s on a multiplex), `"order"` (`"band"`, `"random"`), `"passes"` (0: until it is stopped), `"channels"` (`["5A", "11D"]`) |
| `GET /ensemble` | the multiplex received now: labels, stations, sub-channels, FI, linking |
| `GET /services` | its stations with DLS, slide, format, errors; `?all=true`: the whole station list |
| `GET /services/{sid}` | one station |
| `GET /services/{sid}/slide` | the slide shown now (JPEG/PNG) |
| `GET /services/{sid}/logo` | the station's logo |
| `GET /sources` | channels fed by a stream or a recording |
| `PUT /sources/{channel}` | `{"url": "edi+tcp://host:port"}`: feed a channel from it |
| `DELETE /sources/{channel}` | the channel from the tuner again |
| `GET /monitor` | every multiplex decoded and every station's loudness and errors |
| `GET /metrics` | the same in Prometheus text format |

N1 to N19 are channels for EDI/ETI streams only (`PUT /sources/N1`): they
cover no channel of the band, have no frequency (`null`) and are in
`/channels` while a stream is on them.

Sound: `/stream/<SId>.opus` (Settings > Receiver > Streams on) is an Ogg Opus
stream with the DLS as ICY title.

## Signal

`/signal` (and `signal` in `/status` and `/monitor`):

- `snr`: the SNR shown in the interface, in dB: a mean of about a second,
  never below 0. It is the null symbol's (`snrNull`) except with a second
  multiplex on the channel, where what the points show (`mer`) caps it.
- `snrNull`: the SNR of the null symbol without its TII carriers.
- `mer`: the modulation error ratio of the FIC symbols.
- `nullSnr`: raw, the depth of the null symbol in the last frame, TII
  included, also without sync (for gain control).
- `interference`, `cochannel`: a second multiplex on the channel spoils the
  reception; `cochannel` lists the EIds there as far as known.

`/metrics` has them as `magicdab_snr_db`, `magicdab_mer_db` and
`magicdab_second_multiplex` (tuners and recordings).

## Monitoring

`/monitor` lists the multiplex of the main receiver and those of the side
receivers, each with its source, whether its input delivers, its signal and
its stations. The reception of a multiplex (`quality`) covers the last
minute: the lowest and the mean SNR (`snrMin60`, `snrMean60`; tuners and
recordings), FIC errors (`ficErrorPercent60`), seconds without sync
(`unsyncedSeconds60`) and the audio errors of all its decoded stations
together (`auErrorPercent60`). A station whose sound is decoded has:

- `audio`: loudness after ITU-R BS.1770 in LUFS, momentary (400 ms),
  short-term (3 s), the mean (`mean60`) and the highest momentary (`max60`)
  of the last minute; the sample peak of the last minute in dBFS (`peak60`);
  `silentSeconds`, how long it has been silent (momentary under -55 LUFS);
- `errors`: audio units lost in the last minute (`auErrorPercent`,
  `auErrors`), frames, Reed-Solomon corrections, and the decoder's totals.

The sound of a station is decoded while someone listens, a stream plays it,
or with **Settings > Receiver > Monitoring** on: then every station of the
main receiver's multiplex is decoded, and every multiplex mapped to an
EDI/ETI stream (Settings > Receiver > Channels from streams) gets a side
receiver of its own that stays open. That takes processor time: AAC decoding
of every station.

For an SNMP agent, a pass-through script can poll `/monitor` (for example
every 30 s) and answer from it; for Prometheus:

```yaml
scrape_configs:
  - job_name: magicdab
    metrics_path: /api/v1/metrics
    authorization: { credentials: mdab_… }
    static_configs: [{ targets: ["radio.local:3222"] }]
```
