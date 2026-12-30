# meshcore-cli-rs

Command line interface to MeshCore companion radios and repeaters, written in Rust.

It is a port of [meshcore-cli](https://github.com/meshcore-dev/meshcore-cli), the Python reference, and runs on top of [meshcore-rs](https://github.com/chrstnwhlrt/meshcore-rs). Commands, chaining, chat mode and the output in text and JSON follow the reference, so scripts written for one work with the other.

## Disclaimer

**This project is an independent, community-driven port of [meshcore-cli](https://github.com/meshcore-dev/meshcore-cli) to Rust.**

- This project is **not affiliated with, endorsed by, or officially associated with MeshCore** or its developers in any way.
- This is provided **as-is, without any warranty** of any kind, express or implied, including but not limited to the warranties of merchantability, fitness for a particular purpose, and noninfringement.
- **No guarantee is made regarding functionality, correctness, reliability, or compatibility** with any particular MeshCore device or firmware version.
- Use at your own risk. The authors are not responsible for any damage to hardware, data loss, or other issues that may arise from using this software.
- Protocol implementation is based on reverse engineering and may be incomplete or incorrect.

## Status

The port follows meshcore-cli 1.6.20 (`6648f54` from 2026-12-30), with meshcore_py 2.3.26 as the reference for the protocol.

Devices are reached over a serial port (USB), TCP or BLE. BLE goes through BlueZ and is available on Linux only (feature `ble`, on by default); on other systems the BLE options are accepted and ignored.

Both CLIs were run with the same command lines against a simulated companion (over TCP and over a serial pseudo terminal), a simulated repeater console and a real companion radio with MeshCore firmware 1.18.0, over USB and over BLE. The outputs match, apart from the differences listed at the end of this file and values that change between two runs, like the battery voltage.

## Installation

Rust 1.95 or newer is needed. On Linux the build needs `pkg-config` and the headers of libdbus for BLE through BlueZ, on Debian and Ubuntu `libdbus-1-dev`. `--no-default-features` builds without BLE and needs neither.

```bash
cargo install --git https://github.com/chrstnwhlrt/meshcore-cli-rs
```

Or from a checkout:

```bash
git clone https://github.com/chrstnwhlrt/meshcore-cli-rs
cd meshcore-cli-rs
cargo build --release
# binary: target/release/meshcore-cli-rs
```

With Nix:

```bash
nix run github:chrstnwhlrt/meshcore-cli-rs -- -s /dev/ttyUSB0 infos
nix build github:chrstnwhlrt/meshcore-cli-rs
```

On Linux the user needs access to the serial port, usually through the `dialout` group:

```bash
sudo usermod -a -G dialout $USER
# log out and back in
```

## Usage

```
meshcore-cli-rs <args> <commands>
```

| Option | Meaning |
|--------|---------|
| `-a <address>`, `-d <name>` | BLE device: its address or a part of its name; without `-s` and `-t` the first MeshCore device found (or the last one used) is taken |
| `-P` | pair with the BLE device, asks for its PIN |
| `--pin <pin>` | pair with the BLE device using this PIN (1 to 6 digits) |
| `-f` | take the first BLE device found when connecting fails |
| `-T <seconds>` | BLE scan time (default 2) |
| `-s <port>[:opts]` | serial port, e.g. `/dev/ttyUSB0`; options are comma separated: `baud=`, `dtr=`, `rts=` |
| `-b <baudrate>` | baud rate (default 115200) |
| `-t <host>[:port]` | connect over TCP; a port after the colon counts like `-p` |
| `-p <port>` | TCP port (default 5000) |
| `-l` | list BLE devices and serial ports and exit |
| `-S` | choose a BLE device or serial port from a list |
| `-r` | repeater mode: text console of a repeater, use with `-s` |
| `-j` | JSON output (the init script is not run) |
| `-i` | go to chat mode after the commands |
| `-c <on/off>` | colors |
| `-C` | toggle the classic prompt |
| `-q` | quiet, only errors are logged |
| `-D` | debug logging |
| `-v` | version |
| `-h` | help for arguments and commands |

Commands can be chained, each one takes the arguments it needs:

```bash
meshcore-cli-rs -s /dev/ttyUSB0 sync_time msg Alice "hello" wait_ack
meshcore-cli-rs -t 192.168.1.20 -j get bat get radio
```

`-h` lists all commands with their short forms. `?<cmd>` explains a command in more detail, `get help` and `set help` list the parameters.

Times are seconds, also with a fraction, or carry a unit: `90`, `1.5m`, `2h`, `1d`. This holds for `sleep`, `trywait_msg`, `timer`, `contact_timeout` (`set timeout` at a contact), `sub_telemetry` and `-T`. `req_mma` reads a plain number as minutes, and in the `apply_to` filters `u` and `a` a time with a unit is an age (`u<2d`), a plain number a Unix time.

Some examples:

```bash
meshcore-cli-rs -d MyNode infos                    # BLE, device name contains MyNode
meshcore-cli-rs -s /dev/ttyUSB0 infos              # node information (json)
meshcore-cli-rs -s /dev/ttyUSB0 lc                 # contact list
meshcore-cli-rs -s /dev/ttyUSB0 sync_msgs          # read waiting messages
meshcore-cli-rs -s /dev/ttyUSB0 login Rep1 '$' rs Rep1   # '$' asks for the password
meshcore-cli-rs -s /dev/ttyUSB0 trace 5f,7c        # trace along two hops
meshcore-cli-rs -s /dev/ttyUSB0 apply_to "t=2,u>1d,d" "cn trace"
```

`apply_to` takes the filter and the commands as two arguments, so both need quotes in a shell when they contain spaces or `>`.

### Contacts and received text

A contact is given by its name, in upper or lower case, or by the first characters of its public key. A name that several contacts have, or that is also the start of another contact's key, is refused: nothing is sent, `to` in chat mode keeps the current destination, and the error lists the keys of those contacts. From 12 characters on, which is what `lc` shows, the start of a key always counts before a name. Commands typed at a contact in chat mode go to that very contact, whoever else has its name.

Names, messages and replies come from the nodes of others. Control characters in them are removed before anything is shown, stored or handed to a program, so that a received text cannot drive the terminal. Messages keep their tabs and line breaks, and their further lines are indented so that none of them looks like a message of its own; JSON has the text without the indentation.

### Exit codes

| Code | Meaning |
|------|---------|
| 0 | the commands ran, or chat mode ended (also with Ctrl-C) |
| 1 | wrong options, no connection (in repeater mode also one that breaks), nothing chosen with `-S`, a word that is no command or setting, an init script that cannot be read, output that cannot be written |
| 130 | ended by Ctrl-C (129 by SIGHUP, 143 by SIGTERM) |

A word that is no command (or, after `set` and `get`, no setting) ends the program there: the commands after it do not run, and chat mode does not start. An error a command reports, such as an unknown contact or a missing argument, leaves the code at 0. Ctrl-C at a prompt does not end the program: after `wait_key` the next command runs, and at a password prompt the remaining commands are skipped. The code is 0 then.

### JSON

With `-j` every command prints JSON formatted like Python's `json.dumps` in the reference: same key order, `", "` and `": "` as separators, non-ASCII characters escaped. A command prefixed with a dot (`.get bat`) prints JSON once, without `-j`.

### Chat mode

Chat mode starts when no command is given, with `-i`, or when the last argument is `chat`, `im` or `interactive`. Lines are parsed like the reference does it:

| Input | Meaning |
|-------|---------|
| `to <name>` | go to a contact or channel (`to public`, `to ch1`, `to #test`) |
| `to <name>%<scope>` | the same, with a flood scope |
| `to ..`, `to ~`, `to !` | previous recipient, back to the node, sender of the last message |
| text | message to the current contact or channel; at a repeater, room or sensor it is sent as a command, `send <text>` or a leading `"` sends a message instead |
| `/<cmd>`, `/<name>/<cmd>`, `/<name> <text>` | command at node level, command or message for another contact |
| `/public <text>` | message to the public channel; at node level also without the slash, while in a chat `public <text>` is the text of a message |
| `!<text>` | reply to the last received message |
| `$$<cmds>` | run the line like command line arguments |
| `:<cmd>` | at node level: run a CLI command on the device |
| `@<alias> <args>` | run an alias, see `?alias` |
| `> file <line>`, `>> file <line>` | write or append the output to a file |
| `\|<command> <line>` | send the output to a shell command |
| `<key\| <command> <line>` | run the command and put its output in place of `{key}` in the line (`<\|` for `{}`) |
| `<p,q\| <command> <line>` | the same with one field of the output for each name, split at white space, the last one gets the rest; several `{}` or `{0}`, `{1}` after `<\|` split it too |
| `<p,q;<sep>\| <command> <line>` | the same, split at `<sep>` (any text without `\|`), empty fields stay |
| `a \| b` | run `a`, then `b` |

The output of a `<|` command, the arguments of an alias and the contact name an alias gets with `{c}` are never read as part of the line: quotes, `|`, `>` or `$$` in them stay text. Such a value can be an argument of a command, a message or a destination, but not a command, the program of `|`, `<|` or `handler_attach`, or the text of an alias, which is refused with an error.

`add_known_scopes <scope>,<scope>` names flood scopes to recognise in received packets (`#` is added where it is missing). Channel messages that came in one of them then carry its name, and `set print_scope on` shows it after the path, as in `#test (1,#hansemesh): hi`.

Tab completes commands, contacts and parameters. The history is kept in `~/.config/meshcore/history`, in the same format as the Python CLI, so both share it. `quit`, `q` or Ctrl+D leave chat mode.

### Muting

`mute <contact|channel>` holds back the messages of a contact or channel, `mute` alone lists the muted ones. `focus` holds back the messages of all but the current destination of the chat, `unfocus` ends that. `unmute <contact|channel>`, `unmute` for all, `unfocus` or going to the destination with `to` show the held back messages in the order they were sent. `unread` lists what is held back, and the prompt starts with the number of messages held back, with `F` in focus mode (`[F/3]`). `set focus on|off|toggle` switches the focus mode too, `get focus` shows it. The messages wait in `~/.config/meshcore/<node name>.unread/`, also after the program ended; chat mode shows the ones that are not hidden any more when it starts.

### Handlers

`handler_attach <type> <command>` starts a command and writes every event of the type (`rxlog`, `msgs`, `chan_data` or `telemetry`) as one JSON line to its stdin. What the command prints is shown. `handlers` lists the handlers, `handler_detach <n>` stops one.

```bash
meshcore-cli-rs -s /dev/ttyUSB0 handler_attach rxlog "jq -c .payload_typename" chat
```

`telemetry` gets the readings a sensor pushes after `sub_telemetry <contact> <duration> <min deltas>`, which needs a login with read access. The duration is a time like `3600` or `1h`. The min deltas are the least changes that make the sensor push, given as `channel:type:change` items separated by commas or as JSON like `req_telemetry` prints it. `unsub_telemetry <contact>` ends the subscription, and `?telemetry` explains more.

```bash
meshcore-cli-rs -s /dev/ttyUSB0 login Sensor1 password handler_attach telemetry "jq -c .lpp" sub_telemetry Sensor1 1h 1:temperature:0.5,1:voltage:0.1 chat
```

### Timers

`timer <time> <line>` runs a chat line again and again, with the time in between, and prints the number of the new timer. The line needs quotes when it has more than one word; it may hold redirections, a pipeline or an `@alias`. `-c<contact>` runs it at a contact or channel (`-c~` at the node), `-s<scope>` in another flood scope and `-j` with JSON output. `-x` runs the line the first time at once instead of after the first wait, and `-n<count>` runs it that many times, after which the timer is gone; with `-f` it then prints that it has finished. When the line pipes to a program (`| grep ...`), what the program writes is printed in one piece when it is done, so that it shows above the prompt; with `-u` it goes to the terminal as it comes, like for a line typed in the chat. In chat mode at a contact, `timer` runs the line at that contact; in a channel it is sent as a message like any other text. `timers` lists the timers with the runs they have left, `timer_cancel <n>` ends one.

```bash
meshcore-cli-rs -s /dev/ttyUSB0 timer 15m "rs Rep1" wk   # status of Rep1 every 15 minutes, until Enter
meshcore-cli-rs -s /dev/ttyUSB0 timer -x -n3 10m "chan 1 hi" sleep 21m   # now and twice more, 10 minutes apart
```

On the command line, timers only run while a command waits, so the commands end with `sleep <time>` or `wk`. In chat mode they run while the prompt waits for input, and a `sleep` or `wk` there holds them up until it returns. Leaving chat mode ends all timers.

### Repeater mode

`-r` talks to the text console on a repeater's serial port:

```bash
meshcore-cli-rs -r -s /dev/ttyUSB0 get radio     # one command
meshcore-cli-rs -r -s /dev/ttyUSB0               # interactive console
```

Besides the commands of the repeater firmware, the console knows `clock sync` (also `st` and `sync_time`, sets the repeater clock to the local time), `region download [file]`, `region upload [file]`, `script <file>` and `help`. The history is kept in `~/.config/meshcore/repeater_history`.

## Configuration

Everything lives in `~/.config/meshcore/` on all platforms. Files are only written when that directory exists (`mkdir -p ~/.config/meshcore`), apart from the messages `mute` and `focus` hold back.

| File | Content |
|------|---------|
| `init` | commands run after connecting (not with `-j`) |
| `<node name>.init` | commands run after connecting to this node |
| `history`, `repeater_history`, `region_files_history` | input histories |
| `<node name>.msgs` | received and sent messages, one JSON object per line |
| `<public key>.pass` | password that worked for `login` in chat mode, readable only by its owner, removed by `forget_password` (`fp`) |
| `scopes` | flood scope per channel, one `<channel name> <scope>` per line |
| `<node name>.unread/` | messages held back by `mute` and `focus`, one file of JSON lines per contact or channel; made when needed, also without `~/.config/meshcore` |
| `default_address` | address of the last BLE device, used when no device is given |

`alias <name> <value>` takes only names that start with a letter or digit, since `@` before anything else calls no alias: `@[user] hi` in the chat stays a message. `aliases_load <file>` reads aliases from a JSON object of names and values.

## Differences to the Python reference

BLE works on Linux only, through BlueZ. `-P` asks for the PIN in the terminal, `--pin <pin>` takes it from the command line. The reference passes `-P` on to its library, which since meshcore 2.3.23 refuses it on Linux ("BLE PIN must be 1 to 6 digits"), so there only `--pin` pairs. A `--pin` that is not 1 to 6 digits ends both with that message, the reference with a traceback. The connection is closed however the program ends, also by SIGTERM or SIGHUP. The reference leaves it up after SIGTERM, and the device does not advertise meanwhile. A timer in the middle of its line then also sets the flood scope back, as the reference does only when it ends by itself or by Ctrl-C.

Fixed in this port, where the reference fails or prints wrong data:

- `path <ct>` with `-j` fails in the reference (it reads `out_path_hash_len`, which contacts do not have); here it prints the hash size in bytes under that name. Without `-j` the reference prints no newline after the path, so chained output runs together.
- `req_binary` calls a function meshcore_py does not have; here it sends the request and prints the answer.
- `sub_telemetry` sends the min deltas in the layout the sensor reads them with, as meshcore-rs encodes them: humidity in two bytes of 0.1 %, and each value rounded to the type's step, where meshcore_py uses pycayennelpp's table and cuts off the rest. A value this layout cannot hold is refused with the reason, such as a temperature beyond 3276.7 °C, which the reference sends wrapped around. A sensor's answer cut short prints `None` after an error line, where the reference prints what the bytes there give. `NaN` and the infinities in JSON min deltas count as `null`, which Python reads as numbers. The meshcore-rs README lists the details.
- A trace to a contact (`trace` and `dtrace` in chat mode) uses the path hash size of the contact instead of the node setting, and 3-byte hashes are no longer reversed twice.
- `apply_to ... send` no longer changes the text for the following contacts, and the completion of sensor commands no longer changes the one of repeaters.
- `node_discover` collects every answer. The reference waits anew after each answer and can miss one that arrives right after it. It also checks for known contacts before loading them, so on the command line `add_discovered -a` adds known repeaters again under their key prefix; here the contacts are loaded first.
- Repeater mode keeps the case of file names and takes the rest of the line as the name, so it may contain spaces; the reference lowercases the name and takes only one word. It also does not crash when the port cannot be opened.
- A repeater mode script that runs another script goes on after it. The reference always stops it there with "Error during script execution, exiting", even when the inner script ran without error.
- `-c off` also removes the colors of channel data messages, channel and advert echoes and the repeater console.
- `to <name>` also finds channels whose name starts with "ch"; the reference reads every such name as a channel number and fails.
- A channel argument made of numeric characters that are not digits (like `三` or `½`) is a channel name. The reference takes it for a number and fails.
- `set telemetry_mode_base` accepts every word starting with "dev", like the location and environment modes; the reference only takes "dev" there.
- Contacts and adverts of a type above 4 show as `t:<type>`, as `node_discover` shows them. The reference fails there with a Python error: in `lc`, in `contact_type` in chat mode and in advert echoes, which then also skip `json_log_rx` and the handlers.
- `change_flags` reports "Error setting flags" instead of "Error setting path".
- `change_path` reports a hash mode below 0 (a first hash of one digit gives -1) or above 3 as an error; the reference fails there with a Python error.
- `reset_advert_time` with an unknown contact says so; the reference fails with a Python error.
- `get custom` and `get <variable>` with `-j` print a failed request as `{"error": ...}`; the reference fails with a Python error.
- `get private_key` on a device that does not export its key says so; the reference fails with a Python error.
- `sync_time` (also `st` and `clock sync`) reports a timeout or an error reply without a code like any other error and goes on with the next command. The reference fails there with a Python error and skips the commands after it.
- The node's own name follows `set name` at once: in the chat prompt, for `to` and `to <own name>` and in the message log. The reference keeps the name it read at the last `APP_START` (`infos` and the `get` commands read it again), so until then it shows the old one.
- `set tx` takes values up to 127. The reference sends larger ones too, and the device reads only their lowest byte, so 276 sets 20 dBm.
- `set radio` rounds the frequency to whole kHz and the bandwidth to whole Hz. The reference cuts off the rest after a float multiplication, so it sets 869.462 MHz for 869.4625 and 512.001 MHz for 512.002.
- `add_contact` with a key that is not 32 bytes long reports the command format. The reference sends it, and the device reads the fields after the key into it.
- After `reset_path` a contact reads `"out_path_hash_mode": -1` like one the device reports without a path; the reference keeps the old mode in its copy of the contact until the contacts are loaded again.
- `lc` adds the distances (`d` in the format or the sort order) to its own output only. The reference also stores them in its contacts, so they show up in later JSON of the same run (`contact_info`, `lc -j`).
- A timer whose line cancels it (`timer 1h "timer_cancel 1"`) ends after that run. In the reference it keeps running without a number (with `-n` until its runs are used up, and with `-f` it then reports that it has finished), and its `timer_cancel` then reports each time that there is no such timer. A timer of NaN seconds never runs, with `-x` only once, as in the reference; there its task's error can also show up as a traceback when the program ends.
- A timer's line that pipes to a program without `-u` no longer hangs when the program writes more than a pipe holds before its input ends, as `cat` does with a long output. The reference reads what the program writes only after the line, so the two wait for each other for good.
- In chat mode, what the program of a timer's line writes after its last line end is shown at once, at a terminal on a line of its own above the prompt. The reference holds it back until other output there ends a line, and loses it when a line is entered before that.
- `trywait_msg nan` gives up at once. In the reference the event loop fails on the NaN timeout, and the program ends with "Error: cannot convert float NaN to integer".
- A line of the `scopes` file that is not `<channel> <scope>` is reported as an error. The reference means to do that too, but its message is lost because logging is set up only after the file is read.
- A `scopes` file, repeater mode script or region file that cannot be read or is not UTF-8, and a region file that cannot be written, are reported as an error. The reference fails with a Python error, for `scopes` at every start and for a region file that is not UTF-8 after it sent part of it.
- A history file or `default_address` that cannot be read or written is left aside. With such a `default_address` the reference fails with a Python error at every start or after a BLE connection, and with such a history file prompt_toolkit shows errors instead of reading lines.
- Typos and invisible non-breaking spaces in help texts and output are fixed, `?trace` gives 2 as the flag value of 4 byte hashes (the reference says 3), `?apply_to` and `?telemetry` name all the time units the reference takes, and the help lists all commands and parameters. It no longer offers `e` as short form of `card`, which the reference lists but does not know.

Behaves differently on purpose:

- A wrong password is reported at once ("Login failed"). meshcore_py waits for the timeout, because it only listens for a successful login.
- `msgs_subscribe` and chat mode fetch all waiting messages and show them before the next command runs. meshcore_py fetches them in the background, so the output of the next commands can come between them, and a program that ends meanwhile shows only some of them or none. A handler for `msgs` gets them only if it is attached before `msgs_subscribe`.
- `get max_attempts` exists next to `set max_attempts`.
- A contact timeout of `nan` or `inf` (`contact_timeout`, `set timeout`) shows as `null` in JSON (`contact_info`, `timers`); the reference writes `NaN` and `Infinity` there, which JSON does not have.
- Whole numbers beyond 64 bits are refused with "int too big to convert". Python reads them and fails only when it packs them for the device, partly with another message, or takes them as they are, for example as a retry count or the count of `timer -n`.
- There is no search for companions on the network over mDNS, which the reference does with zeroconf since 1.6.13: `-l` and `-S` list no TCP devices, and `-t` with a name it cannot connect to reports the error instead of looking the name up over mDNS.
- A timer's line that asks for something (`wait_key`, a password, a file name) shows its prompt at a terminal when the one being typed at is done. The reference shows it at once, in place of that one.
- `-D` keeps debug logging with `-j` and `-q`; the reference switches back to errors only once it is connected.
- An error that ends the program shows only its message, where the reference adds a Python traceback: after a failed serial connection, an init script that cannot be read, held back messages chat mode cannot read or remove and a repeater that is gone. Output that cannot be written, on a full disk or into a pipe nobody reads any more, ends the commands with exit code 1; the reference ends them with 120.
- Local time uses the zone the C library of the reference reads from `TZ`, a file first, also under `posix/` or with `./` in its path. A zone name in another case, or one that exists only outside `/usr/share/zoneinfo` while `TZDIR` is unset (as on NixOS), is still found, where glibc uses UTC. The leap seconds of `right/` zones are not counted, and a POSIX rule with an offset beyond 24 hours gives UTC; glibc takes 24 hours there. A POSIX rule whose summer time runs past midnight at the end of the year (like `J365/25`) keeps it for the first hours of the new year, where glibc already shows standard time.
- A command line argument that is not UTF-8 is refused before anything runs. The reference takes it, and commands that send it fail. Such a line in chat mode or the repeater console is reported and skipped; the reference reads it as text it cannot send.
- When the program ends, handlers get the events still queued for them and half a second to finish, and what they print then is shown. The reference kills them at once, so events they have not processed yet are lost.
- A lost connection is logged ("connection lost: ..."), and commands fail at once after it; in the reference each one waits for its timeout.
- A program that a line pipes to (`|`) or reads from (`<`) runs alongside everything else: received messages show meanwhile, and while a timer's program runs, the prompt takes input and the commands on the command line go on. The reference does nothing else until the program is done, so there a timer's program holds up the commands and also finishes before they end.
- `-l` prints "No ble device found" when no MeshCore device is in range. The reference prints it only when it sees no Bluetooth device at all.
- A BLE device that another program on this computer is using is reported as in use after about 3 s. The reference tries to connect for 30 s, then scans for the device and reports that it cannot find it, since a connected device does not advertise. A device is also reported as in use when another program that is still running gets its notifications from a link that dropped; the reference connects and then gets each frame twice. BlueZ can also leave the notifications marked as on after a session failed, with nobody getting them. The device then counts as in use as well, until it is removed from BlueZ (`bluetoothctl remove <address>`) and paired again with `-P` or `--pin`, or until BlueZ restarts.
- Device errors and timeouts read like `device error 6 (ERR_CODE_ILLEGAL_ARG)` or `timed out` instead of a Python object, and `handlers`, `timers` and the JSON of `handler_attach`, `handler_detach`, `timer` and `timer_cancel` leave out internal Python objects.
- When `upload_card` or `upload_contact` cannot reach the map, the error message is the one of the HTTP library ureq instead of the one of Python's requests.
- Input the device cannot take whole is refused with the reason before anything is sent, also in chat mode: a text over 160 bytes (on a channel including the node name and ": "), a login password over 15 bytes, an empty message, node name or command to a node (`cmd`), a command on the device (`cli`, `:` in chat mode) under 2 or over 175 bytes (with its command code it fills the device's 176-byte frame), a NUL character in a text or name, a `:` in the name of a custom variable, a private key that is not 64 bytes long, a contact card under 98 bytes, a raw packet under 2 bytes, a trace without hops or with more than 64, a path, also of a trace, that is not a whole number of hops, a path over 63 hops or 64 bytes, a path hash mode above 2 (mode 3 is reserved), coordinates beyond 90 degrees latitude or 180 degrees longitude, radio settings outside 150 to 2500 MHz, 7 to 500 kHz, SF 5 to 12 and CR 5 to 8, a TX power above the device's maximum and a BLE PIN other than 0 or 100000 to 999999. The reference refuses only a direct message over 160 bytes and a command that does not fit into the 176 bytes. It sends the rest, and the device rejects it (coordinates, radio settings, TX power, PIN and trace paths with ERR_CODE_ILLEGAL_ARG, the short or empty ones as an unknown command), cuts it short or reads it differently. Apart from the private key, meshcore-rs makes these checks, and its README lists them. They assume companion firmware 1.16 or newer; older firmware takes frames of 172 instead of 176 bytes, so there a direct message or a command to a node holds at most 159 bytes.
- What firmware 1.19 drops or cannot handle is refused before sending as well. Receivers with 1.19 drop a direct message or a command to a node (`cmd`) with a control character other than tab and line breaks, and the attempt 255 of a chat message, so more than 255 attempts (`max_attempts`) are refused, as the attempts count from 0; no ACK or reply would come, while receivers up to 1.18 took them. A device with 1.19 does not find a contact with a public key of 32 zero bytes again, so that every change would add another copy (`add_contact`, `add_pending`, `add_discovered`, `change_path`, `change_flags`, `reset_advert_time`). The reference sends them all. Channel messages go out with any character but NUL.
- Further details follow meshcore-rs, whose README lists where it differs from meshcore_py: for example `reload_contacts` forgets contacts removed on the device, names longer than the 31 bytes the device keeps are cut at a character boundary, and an answer cut short is an error, where meshcore_py mostly reads zeros or nothing for the missing bytes.
- The JSON of `req_neighbours` has no empty line after it.
- The line editor is rustyline instead of prompt_toolkit: Tab prints the candidates instead of opening a menu and completes the whole word before the cursor, where prompt_toolkit only looks at the part after a character like `.` or `-`, and `-S` shows a numbered list instead of a dialog. Tab also offers the commands and settings the reference leaves out of its completion, like `sync_msgs`, `recv` or `set arrow_head`. Keys that edit the line follow rustyline's emacs mode where the two differ, as in the steps Ctrl-_ undoes, the search with Ctrl-R and Ctrl-S, Ctrl-X sequences and Alt-T (swaps words), and Ctrl-Space starts no selection; Ctrl-O runs the line, but does not fetch the next one from the history. The prompt keeps its colors for `TERM=linux` and `PROMPT_TOOLKIT_COLOR_DEPTH`, and with `NO_COLOR` set it is shown without any style; prompt_toolkit reduces its colors to 16 or as the variable says, and for `NO_COLOR` leaves out only the colors, so bold and reverse stay. With input from a pipe or a file no prompt is printed, a last line without a line end is run, and control characters stay in the line; prompt_toolkit drops that line, prints its prompts with the lines it reads, warns that the input is not a terminal and takes control characters there as editing keys too (Ctrl-A moves to the start of the line).

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
cargo fmt --check
nix flake check        # package, clippy, rustfmt and tests
```

To build against a local checkout of meshcore-rs:

```bash
cargo build --config 'patch."https://github.com/chrstnwhlrt/meshcore-rs".meshcore.path="../meshcore-rs"'
```

## License

MIT License, see [LICENSE](LICENSE).

## Related Projects

- [meshcore-rs](https://github.com/chrstnwhlrt/meshcore-rs): the Rust library this CLI uses
- [meshcore-cli](https://github.com/meshcore-dev/meshcore-cli): the Python CLI this port follows
- [meshcore_py](https://github.com/meshcore-dev/meshcore_py): the Python library behind it

## Acknowledgments

This project is based on [meshcore-cli](https://github.com/meshcore-dev/meshcore-cli) by fdlamotte and the meshcore-dev community.
