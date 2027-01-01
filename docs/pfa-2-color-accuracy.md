# PFA 2.0 color accuracy and panel qualification

**Release requirement.** The calibrated path must show a repeatable improvement on the target panel over both PFA 0.5 and the Rust Legacy path. A speedup, correct wire bytes or a good-looking monitor preview alone cannot qualify it. Keep the existing firmware, six ink commands and 960,000-byte payload. The [server design](superpowers/specs/2027-01-01-pfa-2-0-design.md#image-rendering) owns the rendering API.

**Implementation status.** The offline renderer accepts six operator-supplied sRGB swatches, maps D65 lightness, reduces out-of-sRGB chroma and can decode the packed result to a PNG. The device trial currently uses nominal inks. The color-managed path, measured profiles, mixture model, qualification suite and physical trials below are requirements for release. No measured profiles or panel results are available yet.

## What we will judge

1. Keep skin tones natural across a range of complexions, including faces in shadow and warm indoor light. Avoid red casts and isolated green or blue specks on faces.
2. Keep gray ramps neutral and ordered. Retain detail in black clothing, dark hair, white fabric and bright clouds. Avoid introducing color into monochrome images.
3. Preserve the hue of skies, foliage and saturated objects. Compress unreachable chroma before moving hue. Preserve recognizable differences between nearby colors.
4. Preserve legibility and intended solid ink colors for weather, scores, text and line art. Keep brand and category colors distinguishable where the available inks permit.
5. Evaluate both output families independently. A shared model name or matching numeric command does not establish a shared physical color.

## 1. Establish the source reference

- Keep the uploaded master and its embedded profile immutable. Decode EXIF orientation once. Record the codec, source profile digest, color tags, transform version and any fallback. Use the same edited master, crop, output dimensions and neutral controls for all renderer comparisons. Run a separate end-to-end comparison against actual 0.5 derivatives.
- Honor a valid embedded ICC profile through a bounded color management engine. Test sRGB, Display P3, Adobe RGB, grayscale and profiled CMYK inputs. For HEIF/AVIF resolve container primaries, transfer, matrix and range at decode. Log conflicting metadata and the chosen interpretation. Prevent the decoder and renderer from applying the same conversion twice.
- Use floating-point linear sRGB with a D65 reference for layout and compositing. Retain extended values until gamut mapping where supported. For ICC conversions, account for the profile connection space white point in the color management engine. Avoid adapting the same color twice. See the [ICC sRGB profile notes](https://registry.color.org/rgb-registry/srgbprofiles). Pin the transform implementation, rendering intent and black-point handling. Start with relative colorimetric intent and no extra black-point compensation before the panel tone curve.
- Treat untagged conventional RGB as assumed sRGB and mark the assumption. A malformed or unsupported profile must surface a diagnostic. Block qualification of an uncertain conversion. Require an explicit fallback for ambiguous CMYK or unsupported HDR transfer functions. Never quietly apply an SDR curve to HDR values.
- Resample premultiplied alpha in linear light. Composite on the chosen background before quantization. Ignore padding and protected text in photo statistics. Keep high precision until ink selection. The performance-optimized 8-bit resizer must pass the same visual checks before adoption in calibrated mode.
- Preserve the saved contrast, saturation, hue and clipping guard. Start calibration comparisons with neutral adjustments. Apply user edits once before the panel transform, document the effective values and preserve the pre-adjustment source. Avoid extra JPEG round trips, automatic saturation boosts and unrequested white balance changes.

## 2. Measure each panel

Generate a native portrait chart with an orientation marker, a chart ID and a machine-readable patch manifest containing pixel coordinates, intended ink index, driver code and output digest. Issue the six solid commands directly through the packer, bypassing adjustment, nearest-color selection and dithering. Verify the following code table against the independent unpacker before sending.

| Ink | Waveshare V2 | Seeed V3 |
|---|---|---|
| Black | 0 | F |
| White | 1 | 0 |
| Yellow | 2 | B |
| Red | 3 | 6 |
| Blue | 5 | D |
| Green | 6 | 2 |

- Capture panel identifier, controller, firmware build, refresh procedure, temperature, illumination, viewing geometry, settling time, instrument model and calibration date. Use the same conditions and illumination for the comparison pair. Wait for the panel to stabilize after each full refresh. Alternate display order and previous content to expose ghosting. Record a fresh physical reading only after confirming repaint.
- Prefer a calibrated reflective spectrophotometer. Retain spectral reflectance where possible and the corresponding XYZ and Lab measurements under D65 and the 2° observer, relative to the same calibrated white reference. Include the panel's actual black and white. Do not normalize each candidate to its own brightest patch. If an instrument reports only D50, record it explicitly and transform both references into one documented comparison space before scoring.
- Use patches larger than the instrument aperture with guard bands. Measure center and edge locations across at least three independent refreshes. Record per-patch medians, range and repeatability. Investigate outliers and spatial variation before averaging. A fixed-exposure RAW camera with a reference target can provide comparative evidence when no instrument is available. Label it provisional. Auto-exposed phone pictures cannot establish absolute accuracy.
- Measure the 15 distinct ink pairs at 25%, 50% and 75% coverage with known patterns. Include horizontal and vertical structure and a representative diffusion pattern. Fit an initial linear XYZ area mixture from the six solids, check it against these measurements, and add bounded interpolation corrections only if they improve held-out mixtures. A physical dither patch is judged as an area, never by pairing each ink dot with an ideal continuous-tone pixel.
- Save an immutable profile revision with panel binding, ink order, raw measurement files and hashes, reference white, measurement conditions, tone curve, mixture model, calibration software version, validation results and status. Preserve XYZ precision. Six hex colors are a convenient display approximation. Never round-trip instrument data through hex for scoring.

## 3. Map a photo to six inks

| Stage | Decision and diagnostic |
|---|---|
| Tone | Begin with the linear Lab lightness curve in the server design. Measure a 21-step gray ramp. If shadows collapse or highlights merge, fit a monotonic curve from measured results, anchor it to panel black and white, and test intermediate tones on a second chart. Record clipped area and effective curve. |
| Reachable colors | Estimate the gamut from measured solid inks and mixtures. At the mapped lightness, reduce chroma along constant Lab hue until reachable. For an unavailable neutral, minimize chroma at similar lightness. Report out-of-gamut fraction, chroma loss and hue drift. A color that fits sRGB can still be unreachable by the panel. |
| Ink choice | Test squared RGB and Lab distance against a slower perceptual reference. Precompute immutable profile transforms and keep stable palette-order tie breaking. Any lookup acceleration must pass the reference patch tests and the same panel gates. Never use the nominal RGB cube shortcut for measured inks. |
| Dither | Compare Floyd–Steinberg, mirrored serpentine diffusion, Atkinson, ordered Bayer and nearest under a fixed profile. Compare residual diffusion in linear light with the legacy RGB reference. Evaluate texture, edge halos, directional streaks and chromatic noise together with patch error. Keep residuals signed and bounded. Never diffuse into or out of protected glyphs. |
| Mixed content | Compose photographs and graphic masks in the same coordinate system. Keep pure black and white graphics on their designated inks. Preserve solid ink regions without diffusion and protect tiny text. Rotate the canvas and mask together before packing. |
| Delivery | Choose the driver solely from the requested format and existing compatibility rules. Use the same semantic inks for both encoders. A wrong panel binding blocks the profile. Keep JPEG and true RGB565 on the continuous-color branch. |

For each trial change one factor at a time. Record a reference render, profile-only change, tone and gamut change, then dither change. Score their combined result on a separate set of images. Avoid tuning a profile on the images used for acceptance.

## 4. Evaluate improvement independently

Freeze the target patches and reference transform **before** tuning. Use identical targets for 0.5, Rust Legacy and each calibrated candidate. Measure two different errors.

- **Reproduction error** compares measured panel output to the fixed source reference. Report in-gamut and unreachable colors separately so an easier tone curve cannot improve the score by moving the target.
- **Model error** compares the prediction from the actual emitted ink pattern to the physical reading. A low value means the preview predicts the panel well. It says little about fidelity to the source by itself.

Use [CIEDE2000](https://cie.co.at/publications/colorimetry-part-6-ciede2000-colour-difference-formula-1) with unit weighting factors for uniform patch differences. Verify the calculation against the [Sharma, Wu and Dalal reference pairs](https://hajim.rochester.edu/ece/sites/gsharma/ciede2000/) including near-neutral and hue-wrap cases. For a simulated patch, unpack the actual bytes, average predicted **linear XYZ** over its interior, then convert to Lab under the chosen reference white. For a physical patch use instrument measurements. Report both independently. Never average gamma-encoded hex values or ΔE values over individual dither dots to predict a perceived color.

Use a held-out set with at least 48 uniform targets spanning skin tones, neutrals, ramp midpoints, primaries, skies, greens and deliberately unreachable colors. Add at least 24 photos and four dashboards, with portraits across complexions, group photos, daylight, tungsten, shadows, snow, sunsets, monochrome images, gradients, captions and fine line work. Use approved local fixtures. Never publish personal images or identifying metadata in CI.

### Proposed acceptance gates

These are starting engineering thresholds for qualification. They are not claims about either panel. Establish instrument repeatability before freezing the thresholds. Report each panel separately and retain failed trials.

| Check | Proposed gate |
|---|---|
| Source conversion | Equivalent tagged test colors within the common gamut agree within 1 ΔE00 against an independent reference transform. Invalid profiles and double conversion fixtures take the expected path. |
| Physical accuracy | For held-out reachable colors, median reproduction ΔE00 improves by at least 10% over the better baseline and exceeds the measured repeatability uncertainty. p95 may increase by at most 1 ΔE00. Publish absolute scores and paired changes. |
| Faces and neutrals | Evaluate each group independently. Neither median may regress beyond repeatability. Investigate any individual deterioration above 2 ΔE00. Record signed lightness, a* and b* errors to reveal systematic casts. |
| Dynamic range | No measured gray-step reversals beyond repeatability. No loss of distinguishable shadow or highlight steps versus the better baseline. Report steps that merge and check gradient banding visually. |
| Visual review | Blind and randomize A/B labels, alternate refresh order, and compare at normal viewing distance and close up under matched illumination. Keep a separate warm indoor lighting review. Require a majority preference among decisive comparisons over each baseline, report ties and block unresolved severe skin-tone, clipping, banding or readability regressions. |
| Protocol and performance | Both formats retain valid codes, orientation and exact lengths. Repeat calibrated cold and warm timings on the Pi after quality passes. A faster candidate that fails color review remains experimental. |

If a baseline is already within measurement noise, mark that group inconclusive and gather more evidence. Never claim improvement from a statistical tie. If a panel fails a gate, retain the previous profile or Legacy on that panel. Attach chart IDs, raw readings, per-patch deltas, photoset IDs, settings, body digests, measurements of spread and reviewer decisions to the qualification record.

## 5. Rollout, diagnostics and rollback

- Track each revision as draft, measured, qualified or retired. Bind it explicitly to a frame. Default migrated frames to Legacy. Keep manual and generic profiles experimental until measured. An operator must explicitly enable a qualified revision. Do not infer a profile from a device name.
- Use the existing server-side render settings and preview APIs. Provide a lossless unpacked ink map, an estimated physical preview at viewing scale and a report containing input assumptions, measurement status, effective adjustments, clipping, gamut loss, ink coverage and profile revision. Identify estimated colors as such. This requires no replacement UI.
- Include source profile digest, color engine revision, reference white, tone and gamut models, actual profile digest, dither mode, mask and renderer version in the recipe. An update invalidates only affected renders. Keep the prior profile and recipe available for rollback. Never change driver commands with a palette.
- For panel trials alternate distinct photo IDs on numeric-only clients or use an explicitly enabled resend-capable token. Confirm the display actually repainted. A successful HTTP request cannot establish that the panel changed. Restore the prior profile, invalidate dependent cache entries and request a fresh display cycle on regression.
