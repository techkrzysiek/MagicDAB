# <img src="web/public/favicon.svg" width="36" alt=""> MagicDAB

A DAB/DAB+ receiver with a web interface. One receiver serves many
listeners in the browser, each on the station of their choice.

- **Inputs:** RTL-SDR, rtl_tcp, HackRF One, DTR-100, ETI/EDI streams, raw
  IQ recordings.
- **Decoding:** written from scratch in Rust: OFDM, FIC/MSC, DAB+,
  slideshow, DLS/DL+, SPI/EPG, TII.
- **DX:** a scanner (once or continuously, by hand or while nobody listens) that
  lists the transmitters heard, TII with a transmitter database and map, a
  change log of the multiplexes (also to Discord and Telegram), ETI
  recordings of multiplexes heard for the first time and a report of their
  first minute (mean and peak SNR, transmitters by TII with distance and
  bearing).
- **Extras:** RadioDNS (logos, the programme guide of stations that send
  none over the air) and RadioVIS, DAB/FM service following with an
  FM-DX-Tuner (TEF668x), loudness meter (EBU R128), public tunnel, the
  receiver's position from a GPS (USB, gpsd, the phone) with a dead zone
  that others do not see into (`docs/gps.md`); on the
  computer it runs on the program plays the sound itself (Windows, Linux
  desktop, Android), the browser decodes nothing.
- **Packages:** Docker, Linux, Windows application with updates, Android app
  (an RTL-SDR stick on USB OTG), macOS (untested).

<p>
  <a href="https://github.com/techkrzysiek/MagicDAB/releases/latest"><img alt="Download for Windows" src="https://img.shields.io/badge/Windows-download-0078D6?style=for-the-badge"></a>
  <a href="https://github.com/techkrzysiek/MagicDAB/releases/latest"><img alt="Download for Linux (x64, arm64)" src="https://img.shields.io/badge/Linux_x64,_arm64-download-FCC624?style=for-the-badge&logo=linux&logoColor=black"></a>
  <a href="https://github.com/techkrzysiek/MagicDAB/releases/latest"><img alt="Download for Android" src="https://img.shields.io/badge/Android-download-3DDC84?style=for-the-badge&logo=android&logoColor=white"></a>
  <a href="https://github.com/techkrzysiek/MagicDAB/pkgs/container/magicdab"><img alt="Docker image" src="https://img.shields.io/badge/Docker-ghcr.io-2496ED?style=for-the-badge&logo=docker&logoColor=white"></a>
  <a href="https://map.magicdab.org/discord"><img alt="Join the MagicDAB Discord" src="https://img.shields.io/badge/Discord-join-5865F2?style=for-the-badge&logo=discord&logoColor=white"></a>
</p>

![Listening: the station with its slideshow and text, the stations of the multiplex and of all multiplexes](docs/screenshots/listen.png)

| Ensemble | Spectrum |
|---|---|
| ![Ensemble: the multiplex, its capacity units and services](docs/screenshots/ensemble.png) | ![Spectrum, SNR, constellation, impulse response](docs/screenshots/spectrum.png) |

## Community

Help, ideas, tunnels for your server and the multiplex changes heard by MagicDAB servers: [the MagicDAB Discord](https://map.magicdab.org/discord). Bugs go to [GitHub issues](https://github.com/techkrzysiek/MagicDAB/issues).

## Star History

<a href="https://www.star-history.com/#techkrzysiek/magicdab&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=techkrzysiek/magicdab&type=Date&theme=dark">
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=techkrzysiek/magicdab&type=Date">
  </picture>
</a>


## Supported tuners and inputs

| Input | Notes |
|---|---|
| RTL-SDR USB sticks (RTL2832U with R820T / R828D) | e.g. RTL-SDR Blog V3 and V4, with bias-T; the packages bring librtlsdr 2.0.3 (osmocom), the Windows one also Zadig |
| rtl_tcp | an RTL-SDR on another computer, over the network |
| HackRF One | receive only, the amplifier always off, LNA and VGA set by the software AGC or by hand (`--hackrf`); Linux and Docker (libhackrf) |
| SoapySDR receivers, e.g. SDRplay RSP | any receiver with a SoapySDR 0.8 module that does 2.048 MS/s (`--soapy driver=sdrplay`); SoapySDR and the module are installed separately, see [docs/soapysdr.md](docs/soapysdr.md). Not tested by us on every model |
| DTR-100 / wRadio C100 USB DAB+ dongle | the dongle demodulates by itself: no spectrum, TII or gain control |
| ETI / EDI streams | `eti+tcp://host:port`, `edi+tcp://host:port`, mapped to channels: N1 to N19 beside the band, or one of the band |
| IQ recordings | `.uff`, raw u8 / s16 at 2.048 MS/s (`.raw`, `.iq`, `.cu8`, `.s16`, `.cs16`, `.bin`), played as channels |
| FM-DX-Tuner (TEF668x) | FM only, for DAB/FM service following |

## Running

- Port: 3222, DAB+ on a phone's keys (8080 is often FM-DX-Webserver's on
  the same computer); an installation from before 0.3.23 keeps 8080,
  `--listen` sets another one.
- Docker: see [Docker on Linux](#docker-on-linux) below. The image is
  `ghcr.io/techkrzysiek/magicdab` (x64 and arm64), the server alone.
- Windows: download `MagicDAB-<version>-windows-x64.zip` from
  [the latest release](https://github.com/techkrzysiek/MagicDAB/releases/latest),
  unpack the whole zip and start `magicdab.exe`. The RTL-SDR stick needs the
  WinUSB driver once: Zadig is in the zip (see `README.txt` there).
- Linux (x64, arm64) as a service, in one command:
  ```sh
  curl -fsSL https://raw.githubusercontent.com/techkrzysiek/MagicDAB/main/install.sh | sudo sh
  ```
  It checks the system (64-bit, glibc 2.35 or newer, and warns when the
  system no longer gets security updates), installs libusb and unzip when
  missing (apt, dnf, zypper, pacman), puts MagicDAB in `/opt/MagicDAB` for
  the user `magicdab` with udev rules for the tuners and a systemd service,
  and opens port 3222 in firewalld or ufw when they are on. New versions
  install by themselves while no one listens (Settings > Internet >
  Updates). Run it again to repair; `sudo sh -s -- --uninstall` (or
  `--purge`, the settings too) removes it.
- Linux by hand: download `MagicDAB-<version>-linux-x64.zip` or
  `MagicDAB-<version>-linux-arm64.zip` from
  [the latest release](https://github.com/techkrzysiek/MagicDAB/releases/latest),
  unpack it and start `./magicdab`: one program with the interface inside
  and the RTL-SDR library next to it (`README.txt` there: udev rules, a
  systemd service). It needs glibc 2.35 or newer (Ubuntu 22.04+, Debian 12+,
  Raspberry Pi OS bookworm+); on older systems use Docker.
- Android: download `MagicDAB-<version>-android.apk` from
  [the latest release](https://github.com/techkrzysiek/MagicDAB/releases/latest)
  and install it on the phone. The app opens the RTL-SDR stick on USB OTG
  itself (no driver app) and plays in the background with the screen off.
  It can serve others through the tunnel and show on the server map, its
  position from the phone's GPS (see `docs/android.md`, `docs/gps.md`). New versions come from the app (Settings >
  Internet > Updates; Android asks before it installs them).
  **Android Auto (experimental):** the car lists the stations and multiplexes
  the app found and plays them, also following a station to another
  multiplex on the road. Android Auto shows an app installed from an APK only
  with "Unknown sources" on: in Android Auto's settings tap "Version" ten
  times (developer mode), then ⋮ > Developer settings > Unknown sources
  ([screenshots](docs/android.md#android-auto-experimental)).
- macOS (untested): download `MagicDAB-<version>-macos.zip` from
  [the latest release](https://github.com/techkrzysiek/MagicDAB/releases/latest),
  one program for Apple silicon and Intel. It is not signed by Apple:
  `README.txt` in the zip says how to open it the first time.
- From source: for working on MagicDAB itself. To just run a receiver, take
  a package or the Docker image: they bring the right libraries, know their
  version and update themselves. A build of your own uses whatever libraries
  the system has (with an old librtlsdr an RTL-SDR Blog V4 receives
  nothing), calls itself 0.3.0 and gets no updates. If you know you want it:
  `cargo build --release -p magicdab` (needs libfaad, libopus, librtlsdr
  2.0.1 or newer) and `npm ci && npm run build` in `web/`. The packages
  are built by `build/windows.sh`, `build/linux.sh`, `build/macos.sh` and
  `build/android.sh`.

### Two tuners on one computer

One MagicDAB uses one tuner. For a second tuner start a second copy with
its own port and data folder; without them it only brings up the window of
the copy already running. On Windows, a shortcut to the second copy:

```
"C:\MagicDAB2\magicdab.exe" --listen 0.0.0.0:3223 --data-dir "C:\MagicDAB2\data"
```

On Linux `./magicdab --listen 0.0.0.0:3223 --data-dir ./data2`; in Docker a
second service in `docker-compose.yml` with another port (`"3223:8080"`) and
its own data folder (`./data2:/data`).
The second copy is at `http://localhost:3223`: in its Settings > Input pick
the other tuner (a second RTL-SDR stick: device index 1).

### Docker on Linux

For a receiver on a server, a NAS or a Raspberry Pi with a 64-bit system
(`uname -m` says `x86_64` or `aarch64`; 32-bit ARM has no image). The image
brings its own RTL-SDR library, which knows the RTL-SDR Blog V4; a MagicDAB
built by hand against an old system library (Debian 11 and 12, Raspberry Pi
OS bookworm: librtlsdr 0.6.0) sees a V4 but receives nothing.

1. Docker, when the computer does not have it yet (`docker --version`):

   ```sh
   curl -fsSL https://get.docker.com | sudo sh
   sudo systemctl enable --now docker.socket docker.service
   ```

2. MagicDAB, with the stick plugged in:

   ```sh
   sudo mkdir -p /opt/magicdab && cd /opt/magicdab
   sudo curl -fsSLO https://raw.githubusercontent.com/techkrzysiek/MagicDAB/main/docker-compose.yml
   sudo docker compose up -d
   sudo docker logs magicdab 2>&1 | grep -i 'admin password'
   ```

3. The web interface is on port 3222 of the computer
   (`http://<its address>:3222`). Log in with the password from step 2 and
   change it in Settings.

- Settings, recordings and the tunnel are kept in `/opt/magicdab/data`.
  Moving from another installation: stop it, copy its `data` folder there,
  then start the container; the admin password and the tunnel address stay.
- Updates: Watchtower from the same file installs each new release at 4:30
  at night (a short break for the listeners). By hand:
  `sudo docker compose pull && sudo docker compose up -d`. To choose the
  updates yourself, name a version in `docker-compose.yml`
  (`ghcr.io/techkrzysiek/magicdab:0.3.N`) and leave Watchtower out.
- An image can be checked against the build that made it (GitHub signs which
  run of which commit it was):
  `gh attestation verify oci://ghcr.io/techkrzysiek/magicdab:0.3.N --repo techkrzysiek/MagicDAB`.
  The same for a downloaded package:
  `gh attestation verify MagicDAB-0.3.N-linux-x64.zip --repo techkrzysiek/MagicDAB`.
- A reverse proxy on another computer or in another container in front of
  MagicDAB: turn on Settings > Access > "Reverse proxy in my network", so
  that the addresses of the listeners are taken from it. It is off on a new
  installation: without such a proxy nobody in the local network can come
  under a made-up address then. The tunnel and a proxy on the same computer
  need nothing.
- Under a path of another web server (`https://example.org/dab/`), or
  inside another program that logs its users in itself:
  [docs/embedding.md](docs/embedding.md).
- Scripts and other programs (monitoring with SNMP or Prometheus, a
  multiplexer): the REST API with tokens from Settings > API,
  [docs/api.md](docs/api.md).
- The log: `sudo docker logs -f magicdab`. When the stick opens, the
  RTL-SDR library names it (for a V4: `RTL-SDR Blog V4 Detected`).
- The stick busy or not opening: the kernel's DVB-T driver holds it. Block
  it and plug the stick in again:
  `echo 'blacklist dvb_usb_rtl28xxu' | sudo tee /etc/modprobe.d/rtl-sdr.conf && sudo rmmod dvb_usb_rtl28xxu`.
- An FM-DX-Tuner for DAB/FM service following, another port, a remote
  rtl_tcp instead of a stick: the comments in `docker-compose.yml`.

## Releases

The Release workflow (each push to main that changes the program, a pushed
`v*` tag, or the Actions tab) builds the packages for Windows, Linux (x64,
and arm64 in a public repository) and macOS and the Docker image
(`ghcr.io/techkrzysiek/magicdab`, the server alone, x64 and arm64) and
publishes them with the release notes; then it starts the Android build
(`.github/workflows/android.yml`), which adds the APK to the release and to
its update manifest when the repository has the signing secrets. Installed copies find new versions in
the update manifest of the latest release and install them from Settings >
Internet > Updates. The manifest is signed (`latest.json.sig`, Ed25519, with
the key in the `UPDATE_SIGNING_KEY` secret): a copy installs a package only
when the signature matches a public key built into it (`SIGNING_KEYS` in
`crates/server/src/update.rs`), so a fork publishing its own updates puts its
own key there.

## License

Copyright (C) 2026 techkrzysiek

MagicDAB is free software under the GNU Affero General Public License v3 or
later (`LICENSE`), with an additional permission for the Microsoft WebView2
and Visual C++ runtime libraries of the Windows package
(`LICENSE-EXCEPTION.txt`). Whoever offers a modified MagicDAB to others over a
network must offer them its source code too (AGPL section 13): set its
address in Settings > Webserver > Source code address, it is shown in About.

The name MagicDAB and its logo are not covered by the license: a modified
version offered to others needs another name.

Third-party components and their licenses: `THIRD-PARTY.md`.
