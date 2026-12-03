# Configuration filename

The device startup settings file is always named `config.caracal` at the SD card root (`/config.caracal`). Use this filename when creating, documenting, or installing a configuration file even if a request varies the order or extension, unless the user explicitly changes this convention.

# Multichannel FLAC

Requests for multichannel FLAC always mean the existing MIC1 FLAC reference plus CRCL companion channels.

# Audio filtering

Use hardware MDF/DFSDM filtering for every supported sampling rate. Never add
software FIR decimation or software high-pass/DC-blocking filters to capture.
Configure hardware clocks and filter parameters to produce the output rate directly.
