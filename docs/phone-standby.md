# Screen-off power measurements on the S24 Ultra

Use the same phone, firmware, radio state, brightness, temperature and charge level. Lock the screen first and sample one One UI control and one OneiOS session, with no user activity. Repeat each with the same background audio on the phone speaker. Keep sensors, notifications and thermal protections enabled. AOD, when available, is a separate scenario.

```sh
oneios-tool phone --serial SERIAL standby oneui-locked 60 > /tmp/oneui.tsv
oneios-tool phone --serial SERIAL standby ios-locked 60 > /tmp/oneios.tsv
```

Use wireless ADB and unplug USB for any battery comparison. Use discharge intervals only; the status, USB and raw current columns are retained so a charging result is not passed off as standby draw. Verify current sign/units on the device (the tool does not infer them). Compare charge-counter deltas over longer runs; a flat total or small delta can be sensor resolution, not zero consumption. Compare CPU busy share using differences in the same run, not absolute counters. ADB sampling itself wakes the device, so use the same cadence and an external measurement for final standby draw.

The command prints TSV with UTC Unix timestamps and waits five seconds between reads. It does not lock or wake the phone. Verify the panel was off and the guest state did not change before comparing. No AOD claim follows from a black frame, a reported connector mode or these samples alone. Start with a cool case; the sample run stops on a missing or above-40°C case readout, and also stops if session state changes.
