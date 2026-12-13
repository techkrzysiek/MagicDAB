# FMLIST / DABLIST TII data integration

Status: 13 December 2026 – prototype only.

No final permission, licence grant, production API agreement or approval
for use by MagicDAB has been confirmed by FMLIST / DABLIST.

## Endpoint used for testing

https://dablist.org/MagicDAB/MagicDAB_dabtx_data.php

This endpoint was used for development testing in an isolated MagicDAB
instance. It has not been confirmed as a public or approved API for
third-party applications.

## Current implementation

- An administrator explicitly starts the online TII database update.
- No automatic download runs during installation or application startup.
- Manual CSV import remains available.
- No multiplex reception data is uploaded or exchanged with FMLIST.
- Requested attribution: `TII data by fmlist.org`.
- Final attribution and licence conditions still need confirmation.

## Isolated test results

The test CSV contained 8,124 lines: one header and 8,123 data records.

The MagicDAB parser accepted 6,131 records.
1,968 records had no TII.
24 records had an invalid numeric TII value.
No invalid EID values were reported.

These results describe the tested dataset only. They are not a guarantee
of completeness or currentness.

## Proposed cooperation

A possible cooperation was discussed in which FMLIST could provide TII
data to MagicDAB through an API. In return, FMLIST could potentially use
multiplex reception data collected by MagicDAB servers through a separate API.

This is a proposal only. No final API contract or data exchange agreement
has been established. This PR does not implement multiplex-data uploads.

## Questions still requiring clarification

1. Is MagicDAB permitted to access and download the TII data?
2. May MagicDAB store, cache, display and redistribute the data?
3. Which licence and attribution conditions apply?
4. Is the current endpoint intended as a public API?
5. What are the API schema, authentication and versioning requirements?
6. What download frequency, rate limits and server load are acceptable?
7. For a possible reciprocal multiplex API: what data, authentication,
   privacy, retention and permitted uses would apply?

## Release condition

Do not treat the current endpoint as approved for production use.

The online download feature must not be merged or released until FMLIST /
DABLIST has explicitly confirmed permission and the API, licence,
attribution and access conditions have been agreed.

If permission is not granted, the download implementation must be
removed or adapted accordingly.
