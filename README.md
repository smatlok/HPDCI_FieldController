# HPDCI_FieldController

Windows x64 desktop controller for HPDCI modules, built in Rust with eframe/egui 0.37 and wgpu. It starts in Simulation mode and embeds a dark-background version of the supplied company logo.

## Try the demo

1. In **Operation**, check four unassigned modules and click **Create Group**.
2. Enter **1000** under **Total Current (A)** and click **Apply**. The group shows **250.00 A per module**.
3. Use **On** and **Off** to change the simulated output state for the whole group. The setpoint remains available when the outputs are off.
4. Click a group name in the table or use the group dropdown to switch controls. **Dissolve Group** releases its members for reassignment.
5. To try the larger table, open **Settings** and click **Load 128 modules**. Loading either scenario resets the simulation.
6. In **Operation**, scroll the module table in both directions. Amber temperature cells mark the three hottest sensor readings across each group. The CAN Trigger Output dropdown selects one module or **None**. The status examples and trigger selection are simulated.
7. Open **Group Monitor** to switch between all modules and a group. Use **Start** and **Stop** to control recording. Choose a time span and use the History slider to review earlier samples. **Follow latest** returns to the live view.
8. Select a module to emphasize its three temperature curves, or click a curve to check for a fit. The dashed projection estimates the steady-state temperature and shows the time constant. Use **Clear fit** to remove it.

Each module belongs to at most one group. The prototype uses non-negative current setpoints, equal division among members, and session-local groups. It starts with 12 modules. Primary, Secondary, and Choke are the three temperature channels shown here. The workspace CAN definition also lists Current Sensor temperature for a later hardware iteration.

The RC prototype fits a single exponential with a free asymptote and time constant. It requires a contiguous window of at least 30 seconds and at least half the fitted time constant. The module must be operating under a measured load of at least 1 A in the fit interval and at the time of the estimate. Unstable current, missing readings, low temperature change, and poor fits suppress the estimate. The projection disappears if current drops below the threshold or moves outside the fitted load range.

CAN temperatures arrive in whole degrees. The live RC fit averages them in windows of up to five seconds and timestamps each average at the center of its samples. It requires at least a 4 °C change in the averaged trace and suppresses ambiguous fits with substantially different steady temperatures. Live estimates are displayed in whole degrees. Plots and copied data use the original readings.

## Live CAN measurements

1. In **Settings**, select the PCAN-USB channel and bitrate, then click **Connect**. The default bitrate is 500 kbit/s. The hardware connection uses the PEAK Windows driver and x64 `PCANBasic.dll` in Windows System32 or next to the executable.
2. Open **Operation**. Modules appear when their cyclic CAN messages arrive. The decoder uses standard CAN IDs `4 + 10 × rotary` for current and voltages, `5 + 10 × rotary` for status, and `6 + 10 × rotary` for multiplexed temperatures. Error flags and the raw error code are available by hovering over the Status cell.
3. Missing values appear as dashes. Electrical measurements and status expire after one second, and temperature channels expire individually after two seconds. A previously detected module with no fresh measurements is marked **Stale**. The output indication requires an asserted Running bit, which the current application firmware does not populate.

**Group Monitor** records the live current, voltage and temperature values from that same connection. It keeps up to 15 minutes of samples at roughly four snapshots per second. Missing measurements appear as plot gaps. **Copy table** in Operation and **Copy plot data** in Group Monitor copy tab-separated text to the Windows clipboard. Ctrl+C invokes the same action when a text input is not focused.

### Group control

Select one or more modules and click **Create Group**. Enter the total group current, which is divided equally and rounded to 0.1 A per module. The maximum is 300 A per module, matching the workspace firmware limit. **Apply** stages the setting while the group is off and sends a new reference while it is on. **On** preloads the current reference before enabling the group. **Off** sends a disable command to each member and is available with stale measurements. Output indications in the table are based on received CAN status.

PCAN reports queueing of CAN control frames. Use the actual measurements and device status to assess the output. Firmware jobs and deliberate disconnect are available after issuing **Off** for groups controlled by this application. Trigger control remains in Simulation. The command encoding and order were tested with a mock CAN transport. Bench testing power outputs is pending.

## Firmware updates

The **Firmware** tab runs the application update protocol from the standalone `HPDCIFieldBoot` and `HPDCI_BOOT` projects.

1. For a simulation, choose **Simulation** and click **Connect** in **Settings**. In **Firmware**, turn on **Catch Bootloader** and click **Simulate power**. Rotary 1 represents a legacy bootloader. To use hardware, connect to the intended PCAN-USB channel in **Settings**.
2. With the colored **Catch Bootloader: ON** button active, the background CAN session responds to each new bootloader announcement, even during an existing update or while another tab is open. The switch stays armed across disconnect and reconnect while the application is open. Turning it off leaves modules already held in the bootloader. **Scan 0–203** is an explicit PING sweep that can also hold modules.
3. Browse for or drop one Intel HEX file. The loader checks record checksums, address ranges, overlap and the C28x application jump target. The filename, sector count and CRC32 are shown before confirmation.
4. Choose one row or select several modules and use **Update**. The worker erases both application banks, programs the populated sectors sequentially, and writes the entry sector last. An update stops the batch on the first failure. **Stop** takes effect at an operation boundary. The **Erase** command performs just the erase.
5. **Blocks ACK** indicates that the device accepted and verified the individual blocks. **CRC verified** also compares the full application image CRC when supported by the bootloader. Use **Start** separately to send the application jump. **Jump ACK** records the bootloader's acknowledgement. **Save log** exports the connection and job history.

The integrated updater was tested in simulation. USB bus timing and real flash readback still need a bench test.

## Build

With a current Rust stable toolchain for Windows x64, run the following from this folder:

```powershell
cargo test --locked
cargo build --locked --release
```

The native executable is built at `target/release/HPDCI_FieldController.exe`. The app uses the system graphics driver through wgpu. The simulation requires no PCAN adapter or runtime. Field and group state live in `src/field.rs`, the Operation interaction in `src/operation.rs`, and the tabs, shared styling, and settings in `src/app.rs`.

## Ideas for later iterations

- **Operation** — define real operating commands with the existing PCAN applications as references. Decide which group edits, current limits, and error states field operation needs.
- **Group Monitor** — connect the history to actual CAN samples and add group controls and measurement logging.
- **Module Detail** — provide a searchable module picker and display the selected module's CAN parameters and live values.
- **Firmware** — verify PCAN operation, flash readback and multi-module behavior on the bench.
- **Settings** — work out what profiles and presets should store.
- **Arbitrary Waveform** — design editing, playback, and CAN trigger controls. The tab currently reserves space for this workflow.
- **Other measurement views** — logging and offline plotting.
- **Display and delivery** — keep controls compact on a 1920 × 1080 display at 125% scaling and verify standalone delivery with any PCAN requirements documented once the adapter is integrated.
