# block-device-driver 0.2.0 local patch

Copied from the crates.io release with its original license and revision metadata.
Adds a conservative `supports_direct_write` capability method to the async
BlockDevice trait and forwards it through the existing `&mut T` implementation.
Existing implementors retain staged writes unless they explicitly opt in.

exfat-slim uses the crate's existing checked `slice_to_blocks` conversion, so
the filesystem retains its `deny(unsafe_code)` policy.
