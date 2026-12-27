## 0.7.213 — preserve transparent GE06 artwork and constrain SAM pitch keys

- **Preserve blended GE06 artwork as OBJ.** The general projected-line texture path may retain per-pixel alpha for compatible LIN output, but the VHHH GE06/shared ground-atlas classifier now treats glTF `BLEND` as artwork-preserving OBJ material even when the material-wide alpha factor is 1.0. Apply this guard before the annular fast path, the ordinary GE06 line candidate path, cargo-curve promotion, and the shared gate/ground atlas line path. This prevents a transparent ribbon or pmm3 ring from bypassing the OBJ safeguard.
- **Map SAM rotate3 into its supported range.** Remap native reconstructed pitch-driver keys and turn angles proportionally into SAM's `[-6, 6]` domain; retain slide geometry while remapping its driver keys. This keeps the SAM.xml limits and OBJ animation keyframes consistent instead of emitting native `[-10, 10]` keys outside the SAM control range.
- Add/retain regression coverage for transparent GE06 ribbons, the annular fast-path transparency guard, and native ±10° pitch keys mapping to the SAM ±6° sample.

Validation: source changes and the exact three reported assertions were reviewed. Cargo compilation/tests remain unverified in this environment because `cargo` and `rustc` are unavailable; patch applicability, source comparison, whitespace, and archive integrity are checked.

## 0.7.212 — repair MSFS2024 jetway closure and fixture initialisation

- Fix the 0.7.211 Rust parse error in the geographic jetway association closure: its local placement/stand-anchor calculations now live in a closure block before constructing `StandJetway`.
- Fix the regression fixture to initialise every required `RawPlacement` field explicitly, including `Guid::NIL`; `RawPlacement` intentionally does not implement `Default`.
- No runtime conversion rules are changed from 0.7.211.

Validation: verified the two reported compiler-error causes are corrected in source, checked the patch and archive structure, and compared the packaged source against the working tree. A Rust build/test run remains unverified because `cargo` and `rustc` are unavailable in this environment.

## 0.7.211 — admit texture-alpha projected LIN ribbons and recover MSFS2024 jetways

- **Fix projected line fall-through to POL.** The previous LIN eligibility check rejected every glTF `BLEND` material, including painted ground ribbons whose material opacity factor is 1.0 and whose transparency is carried only by the source RGBA atlas. LIN generation now preserves that source per-pixel alpha in its cropped texture and rejects only a genuinely translucent material-wide alpha factor. This allows eligible yellow strokes and their coincident backing islands to reach the existing overprint composer and produce one combined LIN instead of leaving the black backing as a separate POL.
- **Read painted-line vertex counts at their declared width.** The MSFS PaintedLine record's vertex count is decoded as a 32-bit value, with bounded count and checked size arithmetic, instead of reading only the low 16 bits. PaintedPolygon and PaintedHatchedArea decoding/export remain part of the same airport-record pipeline.
- **Keep overlay-only airport BGLs.** A BGL containing apron surfaces, painted lines/polygons, edge lights or projected ground meshes but no runway/helipad is now sent through the scenery-only DSF writer instead of being discarded because X-Plane cannot create an apt.dat airport from it. `--ground` still intentionally replaces the MSFS ground layout.
- **Recover missing MSFS2024 jetway associations.** Keep exact number/name/suffix matches first; when source metadata differs, resolve same-number stands using the jetway placement coordinate and reject ambiguous/distant matches. A matched native jetway record with no embedded placement now uses its stand's coordinates and heading as the docking anchor rather than disappearing because `base` was `None`.
- Add regression coverage for texture-alpha LIN eligibility, geographic jetway matching, missing-placement native anchors, and the 32-bit PaintedLine count layout.

Validation: source changes and fixtures were reviewed; whitespace, patch application, source-tree equivalence, and ZIP integrity are checked. Cargo compilation/tests and live MSFS2024-to-X-Plane conversion remain unverified because `cargo`/`rustc` and the current source airport package are unavailable in this environment.

## 0.7.210 — SAM-specific jetway animation rig

- Reworked SAM3 animation retargeting to follow SAM's actual jetway rig conventions rather than merely renaming Laminar animation channels.
- Corrected pitch direction for `sam/jetway/rotate3` and inverted the telescoping translation direction so extension travels along model -Z.
- Restored the independently animated `sam/jetway/wheelrotatec` caster-steering channel; the earlier freeze-at-rest workaround incorrectly removed wheel steering.
- Corrected wheel-roll axis direction and extended SAM OBJ regression coverage to require the steering dataref and reject all Laminar-native jetway datarefs.

## 0.7.209 — fix JetwaySpec test visibility import

- Fix the SAM3 DSF placement regression test to construct `JetwaySpec` through its public defining module, `crate::model::JetwaySpec`, rather than the private import in `crate::jetways`. This resolves Rust error E0603 without changing runtime export behaviour.

Validation: source reference and release metadata checked; patch application and ZIP integrity checked. Rust compilation/tests remain unverified in this environment because `cargo` and `rustc` are unavailable.

## 0.7.208 — separate native and SAM3 jetway export paths

- **Restore native XP12 jetways to the pre-SAM path.** Native mode no longer performs optional SAM geometry/rig measurements while discovering jetway files, never retargets animation datarefs, and retains the original apt.dat 1500/1501 rows plus WED facade generation. The native ramp conversion and facade writer are unchanged from 0.7.200, removing the SAM-specific geometry/placement path from ordinary X-Plane jetway export.
- **Make SAM3 an independent placement backend.** The SAM branch now places each exported custom animated OBJ directly in the airport DSF at the rotunda coordinate and heading used by its SAM.xml instance. It suppresses all native 1500/1501 jetway rows, so X-Plane cannot add its own default jetway facade next to the SAM model. A failed or unsupported SAM conversion is omitted rather than falling back to native jetways.
- **Retarget and validate SAM animations.** Native Laminar jetway drivers are mapped to Stairport's documented `sam/jetway/rotate1`, `rotate2`, `rotate3`, `extent`, `wheels` and `wheelrotatel` controls. The native bogie-steering channel has no equivalent in Stairport's published API, so that passive caster is frozen at its source zero-driver pose instead of using an undocumented dataref. Extension key inputs and the SAM configuration share the minimum tunnel length as `cabinPos`; the parked pose is represented by `initialExtent = parkedLength - cabinPos`, while the authored displacement curves are preserved. SAM exports fail rather than silently retaining any Laminar default jetway animation dataref.
- Add regression coverage for native-vs-SAM path exclusivity, native WED facade output, SAM DSF object placements, absence of native animation references in SAM OBJs, and the minimum-length/initial-extent convention in SAM.xml.

Validation: native ramp and facade source files were compared with the pre-SAM 0.7.200 baseline and are unchanged; patch application, source-tree comparison, whitespace, and archive integrity are checked. Cargo compilation/tests and live SAM3/X-Plane validation remain unverified because `cargo` and `rustc` are unavailable in this environment.

## 0.7.207 — show painted ground patches above pavement and commit empty object stages

- Fix MSFS 2024 yellow PaintedPolygon ground patches being hidden beneath taxiway/apron surfaces. They are airport-surface paint, not runway paint: draped OBJs now use `markings -2`, above pavement but below normal painted lines and textured markings. Actual runway paint remains in the `runways` layer. PaintedPolygon patches retain source priority/order tiers, including overlapping areas.
- Keep the generated solid colour texture in the same `objects/textures` namespace used by other object textures, and assert that the yellow RGBA colour is registered as a `Source::Solid` texture for package output.
- Fix the SAM3 unsupported-rig regression for packages with no other object assets. The no-op object-build fast path now creates an empty staging `objects` directory before returning, allowing the pipeline to commit a successful empty build and then suppress unsupported jetways without falsely reporting an object-stage failure.

Validation: source changes, regression fixtures, whitespace, clean patch application, source-tree equivalence, and ZIP integrity are checked. Cargo compilation/tests and live MSFS 2024/SAM3 conversion remain unverified because `cargo` and `rustc` are unavailable in this environment.

## 0.7.206 — keep SAM3 jetways exclusive and restore MSFS painted ground regions

- **SAM3 jetways are now exclusive.** SAM3 conversion no longer depends on the presence of a pre-recognised art folder to enter the object-first path. Before writing apt.dat, every jetway must have a measured rig, all referenced exported OBJ files present in the pack, and readable SAM model files. A jetway that fails any of those checks is removed from the apt.dat jetway rows instead of falling back to the faulty native XP12 1500 jetway. If no valid SAM instance can be generated, stale or empty `SAM.xml` output is removed and all native/default rows are suppressed. Layout-only `--no-objects` and `--merge` runs suppress SAM jetways as well, because those modes cannot create the custom objects or `SAM.xml`.
- **MSFS painted polygons are restored.** Decode the BGL PaintedPolygon record with its MSFS `Null` child type (`0x0000`) and RGBA polygon body, then write it as a solid draped OBJ patch, preserving opacity and colour. This restores filled yellow patches and other solid airport paint that had been ignored.
- **MSFS painted hatched areas are restored.** Decode the `0x00D8` type, heading, spacing and polygon vertices, then clip each hatch stripe against the source polygon in a local metric plane. Concave outlines are paired into separate interior segments; line style and lighted variants are preserved. Painted-only lines are no longer skipped just because an airport has no runway/helipad line-pass gate.
- Treat airports with only painted lines or painted polygons as non-empty source airport records, so the new features are not lost during model conversion.

Validation: parser, clipping, colour/opacity, and SAM-suppression regression tests were added. Source diff and archive checks can be run here, but Cargo tests and compilation remain unverified because `cargo` and `rustc` are unavailable in this environment.

## 0.7.205 — collapse sub-millimetre duplicate ribbon skins without merging overprints

- Fix the remaining GE06 duplicate-ribbon regression after the same-mesh overprint-island change. A second skin copied from the same indexed ribbon, shifted by a uniform 0.1 mm in X/Z, and carrying unrelated per-vertex heights could be split into a second component. Detect and discard such a duplicate skin for component/topology analysis by matching triangle connectivity, corresponding UVs, and a consistent planar displacement of 0.02–0.5 mm. Vertex height is deliberately ignored.
- Keep truly coincident components separate. The duplicate-skin check requires a non-zero, uniform planar offset, so exact-overlap yellow/black islands continue to remain distinct and can still be paired by the geometry-based overprint matcher.
- Retain the existing connected component's boundary and centreline once, rather than adding duplicate faces that could make an open ribbon appear non-manifold or closed.

Validation: regression conditions and source changes are inspected; patch application, source-tree comparison, whitespace, and archive integrity are checked. Cargo tests and compilation were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.204 — preserve coincident marking islands inside one mesh

- Fix the remaining same-mesh yellow/black overprint regression. The UV-island collector previously kept only one owner for each quantized position/UV edge, so a second coincident ribbon could be welded to the first during component extraction. This caused two disconnected source surfaces to appear as one component before the overprint matcher ran.
- Collect all edge uses, pair genuine adjacent triangles by reversed shared vertex indices first, and permit position/UV fallback only when an edge has exactly two opposite directed uses. Ambiguous coincident/non-manifold edges remain separate rather than cross-connecting overprint layers. Ordinary split-vertex UV-seam adjacency is retained where the edge is unambiguous.
- Keep geometry-based overprint matching unchanged: after extraction, the two distinct same-mesh islands can still be paired into one composed `.lin` feature.

Validation: source changes and diff/patch/archive integrity checks are performed. Cargo tests and compilation were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.203 — restore curved line fitting and align apron repeat fixtures

- Fix Bezier fitting on smooth curves after RDP simplification. Estimate endpoint tangents from a non-uniform quadratic derivative over the first three ordered samples, falling back to the first edge at a genuine sharp corner. Sparse simplified paths no longer use a long chord as a false endpoint tangent, which previously caused valid arcs and closed ribbons to exceed the fit error bound and fall back from `.lin` export.
- Moderate the MSFS 2024 simplification floor so dense projected curves are reduced without collapsing their endpoint tangent information; retain the bounded six-span 2024 profile.
- Fix coincident overprint matching across separate meshes: triangle indices are local to each mesh, so identical index lists must not be treated as the same component unless the mesh index also matches. Same-mesh, distinct-island matching remains supported.
- Correct the VHHH brick-repeat regression fixtures. The plain concrete comparison now uses metre tiling rather than the single-image square flag, and apron-frame expectations apply the same 1.5× material-based repeat as the production projection.

Validation: source changes, regression fixtures, whitespace, clean patch application, and ZIP integrity are checked. Cargo tests/compilation and live airport conversions remain unverified because `cargo` and `rustc` are unavailable in this environment.

## 0.7.202 — correct VHHH brick scale, MSFS 2024 line fitting, and selectable jetway target

- **VHHH brick texture scale:** remove the incorrect MSFS 2024-only condition introduced in 0.7.201. The larger physical repeat now applies to identified brick/paver materials regardless of whether the source package is detected as MSFS 2020, MSFS 2024, or another supported layout. This addresses the narrow-looking brick courses in VHHH rather than tying the fix to the 2024 parser.
- **MSFS 2024 projected lines:** use a stronger error-bounded simplification profile for 2024 projected ground ribbons before cubic Bezier fitting. Genuine corners remain protected, curved paths retain Bezier controls, and the number of spans is capped more tightly. Other simulator versions keep their previous fitting profile.
- **Yellow over black:** allow coincident overprint pairing when the two disconnected surfaces are islands in the same mesh as well as when they are separate meshes. Retain raw islands during backing-layer discovery, and accept a wider range of UV crop densities so the two source layers can be composed into one LIN texture rather than leaving the backing as a separate POL.
- **Jetway target is now selectable:** add `--jetways native|sam3`, defaulting to native X-Plane 12. Native mode keeps Laminar's native jetway animation datarefs and removes any stale `SAM.xml`; SAM3 mode retargets the custom jetway rigs to `sam/jetway/*` and writes the SAM3 legacy `<sets>` / `<jetways>` configuration. Add the choice to the macOS and Windows GUI settings and remember it between runs.
- Add regression coverage for simulator-independent brick repeat, denser MSFS 2024 line simplification with Bezier preservation, same-mesh coincident overprint layers, CLI selection, GUI preference persistence, and native-versus-SAM3 output selection.

Validation: source changes and fixtures were inspected; archive and patch integrity are checked. Cargo compilation/tests and live VHHH/MSFS 2024/SAM3 simulator validation remain unverified because the Rust toolchain and simulator test environment are unavailable here.

## 0.7.201 — improve MSFS 2024 brick scale and Bezier markings; export SAM3 jetways

- Increase the metre-based repeat of MSFS 2024 brick and paver apron materials by 1.5× so the X-Plane texture tiles occupy a larger physical area and the visible brick courses are less narrow. MSFS 2020 and other source simulators retain their existing scale.
- Simplify painted-line centrelines before fitting cubic Bezier paths, cap the normal fitted path at eight spans, and avoid falling back to dense source polylines. Straight markings remain compact two-anchor lines; curved markings use Bezier handles.
- Detect coincident yellow/black overprint layers by their geometry, compose both source atlas crops into one RGBA texture, and emit one `.lin` feature. When both crops cannot be composed safely, retain the original artwork rather than silently dropping one of the layers.
- Convert the supported MSFS jetway rig animations to Stairport SAM3 `sam/jetway/*` datarefs, including separate wheel-steering and left-wheel-roll controls. Measure each model's SAM geometry from its ModelInfo IK chains and glTF meshes, write one legacy SAM3 `<set>` description per distinct model, and write an instance for each successfully exported jetway in the scenery's root `SAM.xml`. Retain signed extension travel so fixed bridges and models with a retracted pose can start at the correct length. Unmeasurable or unwritten custom jetways are reported rather than emitted with fabricated dimensions.
- Add regression coverage for MSFS 2024 brick tiling, SAM animation retargeting and measured geometry, signed extension travel, and complete SAM XML instance generation.

Validation: source changes, regression fixtures, XML-generation logic, and patch/archive integrity are statically checked. Cargo compilation and tests were not run because `cargo`, `rustc`, and `rustfmt` are unavailable in this environment; a live X-Plane/SAM3 conversion has not been run.

## 0.7.200 — correct touching-apron and brick-repeat regression fixtures

- Correct the touching-contour regression: the secondary component is a four-vertex loop (three new vertices plus the shared articulation vertex), not a triangle. Assert that the articulation appears exactly once and that the other three vertices remain on the secondary side. The parser continues to retain the complete source boundary rather than dropping a valid corner.
- Correct the two brick-pavement repeat fixtures to use a 9 m square. The test helper's final argument is a side length in metres; the previous `0.00008` value described an 0.08 mm polygon, which was rejected as degenerate before brick classification could be tested. The corrected fixtures exercise metre-based UV spans for both the explicit `Surface::Brick` case and material-name detection with an unknown surface code.
- No production apron-boundary or brick-classification logic is weakened to satisfy the tests.

Validation: source changes and fixtures inspected; ZIP/patch integrity and clean application are checked. Cargo tests could not be run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.199 — DSF progress reporting and complete MSFS apron components

- **Fixed misleading object-build inactivity timeouts.** The watchdog previously saw no updates while `dsf::build_tiles()` grouped and encoded all tiles, so a busy DSF operation could be mistaken for a frozen airport and detached after 30 seconds. The DSF writer now reports progress inside placement indexing, line-fragment matching, polygon grouping/pool packing, painted-line pool packing, and tile encoding. Progress messages identify the tile and current sub-stage.
- **Prevented incomplete conversions from reporting success.** When an airport's object build is actually skipped or fails, the overall conversion now reports the number of skipped object builds and returns exit code 3. Airport layout files may still be written, but the package is explicitly reported as incomplete rather than successful.
- **Reduced noisy apron logs.** Individual `ground apron N` UV-heading messages are now DEBUG-level. A single INFO summary reports the number of textured apron components, emitted POL features, degenerate outlines, and distinct headings.
- **Preserved all disconnected MSFS apron surfaces.** The BGL apron parser previously retained only the largest boundary loop from a triangulated apron record. Smaller disconnected exterior components could therefore disappear, making parts of the pavement look shrunk. The parser now preserves every exterior component, while excluding nested hole boundaries and falling back to the original outline for non-manifold input.
- **Kept brick texture tiling consistent across components.** All exterior components from one BGL apron record now use shared texture bounds calculated from the union of their vertices, while retaining the primary contour as their common origin/heading frame. The record heading is resolved once (including an intentional zero for ambiguous shapes), so a secondary island neither restarts the brick pattern nor invents a different rotation.
- **Prevented brick textures from being stretched as single-image decals.** Brick/block materials retain their metre-based repeat even if the source's single-image flag is set on a small square apron; this avoids the inconsistent apparent brick size between small and large pavement patches.
- Containment now tests crossings along candidate edges, not just vertices, so a separate surface in a concave notch is not misclassified as a hole.
- Added regression coverage for DSF sub-stage progress, disconnected and touching apron components, nested holes/concave contours, shared texture coordinates, and brick texture repeat scale.

Validation: patch and archive integrity checks are performed for this release. Rust compilation, Cargo tests, and a fresh VHHH simulator conversion still require a local Rust toolchain and scenery test environment.

## 0.7.198 — fix DSF tile iterator and remove unnecessary mutability

- Call `.into_iter()` on the `Vec` returned by `dsf::build_tiles` before `.enumerate()`. This fixes the reported E0599 compilation failure while preserving tile ordering and the existing per-tile progress reporting.
- Remove unnecessary `mut` from the fitted marking path collection; no path data or Bezier behaviour changes.
- No watchdog, texture, material, or Bezier algorithms are changed in this release.

Validation: source diff and whitespace checks performed; the release source ZIP and incremental patch are checked for integrity and clean application. Cargo compilation/tests were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.197 — selective terminal Bezier correction and detailed 30-second stall recovery

- Keep the Bezier repair selective: only a terminal span of an open line is straightened when its ordered source tangent follows the chord, source samples stay within the bounded chord tolerance, the source bow is at most 25% of the fitted-control bow, and the fitted controls introduce at least 0.08 m more bow than the source centreline. This avoids flattening genuine shallow curves whose fit exaggerates their curvature. Interior handles and closed loops are never zeroed.
- Add a 30-second inactivity watchdog around input discovery, package loading, each airport layout conversion, and each package object build. Timeout diagnostics identify the last active stage and, where available, the package, ICAO, BGL, SimProp container, model GUID, texture, or duplicate texture-copy path; the affected item is skipped and remaining packages/airports continue.
- Propagate the watchdog token into parallel model and texture workers. A bounded-child guard suspends the enclosing stage timer while a child image worker or killable KTX2 decoder is using its own 30-second/20-second deadline; this prevents the parent from discarding a whole package at the same instant a single bad texture is being quarantined.
- Fix a second unbounded texture-stage read: comparing same-named package texture copies previously used raw `std::fs::read` inside `images_of`, with no per-file timeout or progress reporting. These reads now use the bounded image reader and report the exact copy being checked. If a copy is unreadable or times out, it is retained as a distinct texture and conversion continues rather than merging it with an empty file or hanging texture indexing.
- Add progress details while indexing and expanding MSFS 2024 SimProp containers. Use bounded reads when checking previously generated atlas sheets as well. A timed-out per-image operation now logs its exact source path and error at warning level; bounded-child timers restore the enclosing package/model/texture stage when they finish, including when parallel sibling tasks report progress concurrently.
- Add a watchdog regression test proving a parent 30-second timer yields to a bounded child operation, alongside the timeout-reason, progress-refresh, and cross-thread progress-context tests.

Validation: source changes reviewed; `git diff --check`, package ZIP integrity, clean-base patch application, source-equivalence checks, and static inspection performed. Cargo compilation/tests were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.196 — fix optional parallax material lookup during texture grouping

- Fix the `split_by_texture_glowing` parallax-room grouping closure: retain the `&Material` returned by the optional material filter while retrieving its parallax settings, instead of passing `Option<&Material>` to `material_colour`.
- Keep the 0.7.195 parallax-window RGB factor scoped to the window texels in the rooms composite. This is not a restoration of general textured-image RGB tinting.
- No texture conversion, alpha handling, cache-key, or Bezier behavior is otherwise changed.

Validation: patch and ZIP integrity checks performed. Cargo compilation/tests were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.195 — restore masked parallax window factors and correct opaque-copy regression fixture

- Apply a parallax material's gamma-encoded RGB factor only to the window texture's own texels while composing the day rooms image. The behind-window room atlas remains byte-for-byte unchanged; no general textured-image tint planner, pixel pass, or `applying RGB` conversion stage is restored.
- Include the parallax window factor in the rooms-composite cache key and output filename so different material factors cannot collide. Night rooms remain driven by their emissive texture/factor and are not multiplied by the day base-colour factor.
- Correct the opaque-copy regression fixture to use a unit alpha factor for its BLEND sharing material. Alpha-factor scaling remains independently covered by `faint_blended_materials_that_are_not_glass_keep_their_alpha`; the opaque-copy test now specifically checks that the original-alpha file and fully opaque copy are both retained.

Validation: source changes reviewed; Cargo tests require a Rust toolchain not available in this environment.

## 0.7.194 — restore non-tint material handling and alpha-only texture behaviour

- Keep textured image RGB byte-for-byte unchanged: baseColorFactor RGB is ignored for ordinary textures and parallax-room composites. Do not recreate tinted copies or colour-specific texture variants.
- Restore separate alpha-only handling for textured non-glass BLEND/MASK materials. The material alpha factor scales source alpha only; source RGB is preserved. These copies remain associated with the original texture for texture fixes.
- Restore white as a valid generated solid-colour texture for untextured materials. This keeps smooth-metal building wall darkening and ordinary untextured white materials working.
- Keep textured glass alpha scaling independent of RGB, and correct the OBJ8 glass test fixtures so their “textured glass” materials actually name a texture.
- Use direct source-image plans for fully opaque marking textures; run transparent-texel bleeding only when the image contains transparent texels. Same-image marking pieces with different record RGB values therefore share the same source texture and `.pol` definition.
- Preserve untextured/decal solid colours, alpha-only glass copies, opaque alpha copies, night textures, marking layer offsets and KTX2 conversion. Update regression expectations for the intentionally shared un-tinted object/room/decal outputs.

Validation: source changes and regression expectations reviewed; `git diff --check`, package ZIP integrity, clean-base patch application and source-equivalence checks passed. Cargo compilation/tests were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.193 — restore GlassCopy source handling and clean compiler warnings

- Restore the `Source::GlassCopy(..)` arm in the texture-write report match. Glass alpha-copy textures remain written and counted as ordinary output textures; they do not have a dedicated report counter.
- Remove a duplicated `#[test]` attribute in `fixes.rs`.
- Remove an unnecessary `mut` from the projected-line texture crop and delete the now-empty material lookup left after the RGB recolouring removal.
- Keep all 0.7.192 behavior, including the complete removal of textured-image RGB recolouring and the terminal-Bezier correction.

Validation: source diff and whitespace checks performed; ZIP and patch integrity checked. Rust compilation/tests were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.192 — remove textured-image recolouring and flatten spurious terminal Bezier bows

- Remove the full textured-image RGB recolouring feature: glTF `baseColorFactor` and `COLOR_0` are no longer baked into textured albedo/atlas images or used to create per-colour image copies. Textured materials retain their original source RGB. Untextured material colour variants remain available, as do alpha-only glass/fade operations and the separate X-Plane ground-brightness compensation.
- Remove the apron/decal per-colour PNG-copy planner and writer (`Planner::coloured`, `Source::Coloured`, `FadeBase::Coloured`, `convert_coloured_capped`), its report counters, texture-fix filename alias, and obsolete tint-copy benchmark example. Textured decal records reuse the original source image; flat source textures may still be represented as colour-only solids without rewriting a textured image.
- This also removes the `applying RGB #...` texture conversion stage emitted for apron/decal colour variants. It was pixel recolouring, not KTX2 decoding; the KTX2-to-PNG tools and ordinary format conversion remain intact.
- Trace `earth.wed.xml` for `msfs_atlas_line_cf8b98e61f28.lin`: terminal node 130083 at 22.305689324, 113.916099683 has zero handles. The outgoing handle on preceding node 130082 bends the final 12.7 m span by about 0.21 m. Straighten open terminal spans when their ordered source samples deviate by no more than 4% of span length (bounded to 0.08–0.60 m), preserving the previous span's incoming handle via the WED split-node representation. Apply the same rule to the first terminal span; closed loops and clearly curved terminal spans remain unchanged.
- Add a WED-derived regression for the measured 12.7 m terminal segment and a control case for a genuinely curved ending. Keep the existing source-colour and decal-opacity behavior for flat solids and alpha fades.

Validation: source scans confirm the active recolour functions, per-colour planner variants, and `applying RGB` log path are removed. Patch application, whitespace and ZIP integrity checks will be performed on the release artifact. Cargo compilation/tests and live airport conversion were not run because the Rust toolchain is unavailable in this environment.

## 0.7.191 — restore closed-seam source anchor scope

- Fix the 0.7.190 compile failure in `simplify_marking_polyline`: retain the original first source point in the function scope after moving noisy-seam classification into `marking_polyline_has_closed_seam`.
- Keep the original anchor used by the closed-ring farthest-pivot search and reverse-chain construction. This is a scope-only correction; closed-seam classification and open-dead-end behaviour are unchanged.

Validation: source/patch/ZIP checks performed. Cargo compilation and tests were not run because the Rust toolchain is unavailable in this environment.

## 0.7.190 — preserve noisy closed-ring seams without joining open dead ends

- Recognize a slightly offset closed seam only when its gap is bounded by the simplification tolerance and adjacent sample spacing, and its incoming/outgoing directions form a smooth continuation. Exact closed seams remain accepted regardless of corner angle.
- Snap both ends of a recognized simplified ring to its original final seam sample. This retains the explicit closing sample required by downstream marking geometry while removing the small seam gap caused by noisy source sampling.
- Keep nearby open paths open when their endpoint tangents do not continue through the seam; add regression coverage for a near-crossing open path.
- Preserve the previous closed-ring simplification, open dead-end and texture-processing behaviour.

Validation: the supplied circular fixture's 5.33 mm endpoint mismatch is now treated as a smooth closed seam; a nearby open near-crossing with opposing endpoint tangents remains open. `git diff --check`, patch application and ZIP integrity checks performed. Cargo tests were not run because `cargo`/`rustc` are unavailable in this environment.

## 0.7.189 — preserve closed marking-polyline seams during simplification

- Keep closed rings out of the open-polyline simplifier fallback. When the closed-ring pivot is too close to the seam to split safely, retain the original cyclic samples instead of risking removal of the final seam point.
- Restore the explicit final source seam sample after cyclic simplification. If a surviving point is already within the 1 mm closure tolerance, snap that point to the exact original final sample; otherwise append the original final sample. This prevents endpoint de-duplication from leaving a closed marking polyline open.
- Strengthen `closed_marking_polyline_is_simplified_without_opening_its_seam` to assert that the exact source closing sample is retained, in addition to the existing closure and geometric-error checks.
- Leave open-line dead-end stitching and zero-handle endpoint behaviour unchanged.

Validation: source diff and patch application checks performed. Cargo tests and compilation were not run because the Rust toolchain is unavailable in this environment.

## 0.7.188 — keep dead ends separate and accelerate PNG colour variants

- Prevent the converter from rejoining independently extracted open line components across visible gaps. Component-level stitching is now limited to effectively coincident end caps (1 mm, or 2 mm for the fragmented-UV recovery path) with almost exactly opposing outward tangents. Material/UV similarity alone is not enough to reconnect dead ends.
- Tighten the final DSF `.lin` merger to 1 mm endpoint coincidence and near-straight continuation (direction dot at least 0.995). A 5 mm real gap, larger gaps, corners and unrelated dead ends remain separate line features.
- Fix a third source of forced reconnection: open paths whose endpoints happened to be within 2.5 cm (or within 8% of their width) were being classified as closed loops by the curvature classifier, simplifier, Bezier fitter and closed-feature writer. Closed-loop inference now requires 1 mm or less, and WED's duplicated end records must actually coincide. A nearby return leg can no longer be mistaken for a closed ring.
- Remove Bezier handles from both free ends of every open path. The endpoint remains a straight termination; only interior bends retain cubic handles. Closed loops retain their cyclic handles. This avoids creating outward hooks at dead ends even when an upstream source path is curved.
- Clarify that `applying RGB` is a glTF `baseColorFactor` pixel-colour variant, not KTX2/PNG container conversion. Manually converting the input to PNG therefore does not remove this required operation. The converter now reports source-read start/completion separately from pixel decode/resize/bleed/colour work, then reports elapsed transform time and output size.
- Keep the transparent-texel bleed fast path for PNGs with no fully transparent texels, and reuse the exact squared-Euclidean distance-transform work buffers across rows and columns. This avoids tens of thousands of short-lived heap allocations on large atlas textures while keeping the result exact and O(width × height).
- Add regression coverage for 5 mm dead-end gaps at both component and DSF export stages, near-returning open paths that must not become closed loops, zero-handle open ends, and the no-transparent-pixel PNG fast path.

Validation: exact 2-D distance-transform logic checked independently and source-level patch/whitespace checks performed. Cargo tests and a live MSFS2024 airport conversion were not run because the Rust toolchain is unavailable in this environment.

## 0.7.187 — stable ordered-chord Bezier endpoint tangents

- Fix the remaining curved-dead-end handle regressions. A single first source edge can be a short cross-section/triangulation artefact and does not reliably represent the road/painted-line direction. Endpoint tangent estimation now uses the earliest source sample in path order that reaches a bounded baseline measured from the exported endpoint anchor.
- Scale the tangent baseline to half of the adjacent fitted span and cap it at 0.5 m (with a 0.035 m minimum). This selects a stable local chord without averaging far enough to let a nearby crossing or return leg take over. The end tangent uses the mirrored reverse-order rule.
- Preserve the existing forward-only handle projection, one-third adjacent-span length limit, interior handles, closed-loop handling, bulk KTX2 conversion and mixed VHHH road/pavement routing.

Validation: exact geometry checks against both reported failing fixtures; Cargo tests and compilation were not run because the Rust toolchain is unavailable in this environment.

## 0.7.185 — ordered dead-end Bezier tangent baseline fix

- Fix the remaining near-crossing endpoint-handle regression. The tangent search now measures each candidate against the emitted endpoint anchor while considering source samples strictly in their original path order. A later branch that passes close to the dead end cannot hijack the tangent, and the handle follows the intended baseline represented by the exported `.lin` endpoint coordinate frame.
- Apply the same anchor-relative, ordered-sample rule symmetrically at the start and end of open Bezier paths. Keep the existing forward-only projection and one-third adjacent-span length cap; interior handles and closed loops remain unchanged.
- Retain the dedicated Finder-based KTX2 Converter page and all previous texture, placement, line and curve fixes.

Validation: exact regression-fixture geometry review and `git diff --check`. Cargo tests and compilation were not run because the Rust toolchain is unavailable in this environment.

## 0.7.184 — dedicated Finder-based KTX2 converter page

- Move standalone KTX2-to-PNG conversion out of the Textures repair page into a dedicated **KTX2 Converter** page in the macOS UI.
- Add separate Finder-backed source selection and PNG Save As dialogs. The source picker intentionally shows all files so uppercase `.KTX2` and compound `.PNG.KTX2` filenames are selectable regardless of extension-filter behavior. Keep editable source/destination paths visible, default the destination beside the source, and retain the selection so a user can retry without reopening both dialogs.
- Add a dedicated conversion status and log on the new page, plus a page-level Cancel action while the isolated conversion job is running. Texture repair no longer mixes its texture-pack controls with standalone image conversion.
- Validate that the selected source exists and the destination has a `.png` extension before starting the CLI job.
- Print and flush the source KTX2 path before decoding so the GUI receives immediate feedback rather than appearing idle while the isolated worker transcodes the texture.
- Preserve the existing CLI converter, isolated 20-second decoder worker, output staging, and per-file fault isolation.

Validation: static call-path review and `git diff --check`. Cargo build and macOS Finder/UI execution were not available in this environment.

## 0.7.183 — dead-end Bezier tangent and bounded KTX2 fallback

- Estimate free-end Bezier tangents from the ordered source-centreline endpoints themselves, not fitted anchors that may be laterally offset from the sampled ribbon. This prevents ribbon-width offsets from pulling dead-end handles sideways and creating outward curls.
- Restrict inline KTX2 decoding to unit tests. Packaged conversions must use the killable isolated decoder process; if the executable cannot be located, the individual KTX2 is quarantined and skipped instead of falling back to an unbounded in-process Basis decode.
- Preserve sibling texture processing when one KTX2 cannot be decoded safely.

## 0.7.182 — accept typed truncated KTX2 errors in quarantine regression test

- Fix the remaining malformed-KTX2 quarantine test failure. Its fixture contains the 12-byte KTX2 identifier but intentionally omits the required header and level index, so the parser correctly returns `TextureError::Truncated { container: "KTX2", .. }` rather than `Malformed`.
- Extend the regression assertion to accept the parser's typed truncation result while continuing to require that the malformed file itself is quarantined and a sibling KTX2 path remains enabled. No runtime parser behaviour or error classification is weakened or changed.
- Bump Cargo package, lockfile and README release versions to 0.7.182.

Validation: source-level assertion/call-path review and `git diff --check`; Cargo tests and compilation were not run because the Rust toolchain is unavailable in this environment.

## 0.7.181 — restore native KTX2 block pass-through and mip-chain alpha inspection

- Restore direct KTX2 parsing in the normal texture conversion path instead of normalizing every KTX2 to a PNG before format selection. Complete, power-of-two BC1/BC2/BC3 mip chains now remain lossless DDS outputs; incomplete chains, transformed textures, Basis payloads and formats requiring pixel operations still use PNG.
- Preserve original BC1/BC2/BC3 KTX2 files for plain and opaque `Source::Single` material writes when the header-only planner confirms a DDS result. Other planned transforms continue to decode in the isolated, killable KTX2 worker, so Basis and faulty files retain their per-file timeout/quarantine protection.
- Restore full mip-chain transparency inspection for directly encoded KTX2 data. BC1 punch-through and RGBA transparency in lower mips are now detected instead of being missed by a level-0-only PNG normalization.
- Correct the malformed-KTX2 quarantine test to accept the typed `Malformed { container: "KTX2" }` result, rather than expecting only `Unsupported`, `Worker`, or `Timeout` errors.
- Add an object-planner regression test proving a full-mip BC1 KTX2 source remains the original source through planning and is written as a valid four-level DDS.
- Retain the 0.7.180 fixture-call compile correction and all earlier KTX2 worker, PNG conversion, VHHH placement, road-object and Bezier fixes.

Validation: source-level call-path review, targeted regression tests added, `git diff --check`, patch application and ZIP integrity checks. Cargo tests/compilation could not be run in this environment because `cargo`, `rustc`, and `rustfmt` are unavailable.

## 0.7.180 — KTX2 fixture compile fix and test-only helper cleanup

- Fix the KTX2 file-conversion regression test to use the current five-argument fixture helper signature while retaining its intended 2×1 image dimensions and uncompressed supercompression scheme. This removes the `E0061` compile error without changing KTX2 runtime behavior.
- Rename the unused overprint-peer mesh binding while retaining the existence check, removing the `peer_mesh` warning without changing the overprint fallback logic.
- Compile legacy helper functions used only by unit tests under `cfg(test)`, preserving their regression coverage while removing dead-code warnings from normal library builds. Remove two helper functions that have no callers.
- Preserve all 0.7.179 KTX2 worker, texture-name, PNG conversion, VHHH placement, and Bezier fixes.

Validation: exact call-site/signature check, source-level test-dimension check, `git diff --check`, patch-application check, and ZIP integrity check. Rust compilation and Cargo tests remain unexecuted in this environment because `cargo`, `rustc`, and `rustfmt` are unavailable.

## 0.7.179 — KTX2 worker test dispatch and original-format texture naming fixes

- Fix KTX2 conversions invoked from Rust test harnesses. `current_exe()` can point to the libtest executable, which accepts the hidden worker arguments as test filters and exits with status 0 without writing an image. Resolve Cargo's sibling `msfs2xp` binary when available; when tests are run without that binary, invoke the decoder directly inside the test process. Normal application conversions continue using the killable worker process and hard timeout.
- Detect KTX2 by its 12-byte container signature before trusting the file suffix. A `.KTX2`-named DDS/PNG is now handled according to its actual format, while truncated or unknown files with a KTX2 suffix still take the KTX2 error/quarantine path.
- Preserve the original container's output-format metadata during object texture planning. Path-based KTX2 reads are normalized to PNG for safe decoding, but BC1/BC2/BC3 KTX2 files with a complete mip chain now retain their `.dds` output name rather than being incorrectly named `.png`.
- Add regression tests for worker dispatch without an application binary, misleading KTX2 suffixes, and KTX2 header-based DDS naming. Existing decal, block-texture, image flip, mip-chain, normal-map, tint, and planner tests remain unchanged.

Validation: source inspection, regression test additions, `git diff --check`, patch-application checks, and ZIP integrity checks. Cargo compilation and tests could not be run because `cargo`, `rustc`, and `rustfmt` are unavailable in this environment.

## 0.7.178 — KTX2-to-PNG utility, isolated KTX2 decoding, and projected-object placement fixes

- Add a `ktx2-to-png` command that decodes a KTX2 file to a full-resolution, top-row-first RGBA PNG. The macOS Textures tab also has a file-picker action for this conversion, with a selectable log and output path.
- Move KTX2/Basis transcoding into a dedicated helper process with a 20-second hard deadline. If a decoder stalls, terminate that process, quarantine only that source file, and continue with other textures instead of leaving detached native decoder threads or disabling every sibling KTX2 in the airport.
- Route path-based planning/probing and byte-based texture decode/transform/convert paths through the isolated KTX2 normalization step, so early material classification, later texture writing, ground/decal transforms and model-texture conversion share the same fault containment.
- Stage the PNG beside the selected output before replacing it, so conversion also works across volumes and an existing PNG is not removed until a complete replacement is ready.
- Correct VHHH road-object placement by preserving the original projected-mesh origin. Road-marking meshes are now written as origin-anchored draped OBJ objects per visible texture group instead of being split into independently centred objects; their original MSFS placement latitude/longitude and heading are applied once by the normal shared-object placement path. This avoids cumulative centre/heading offsets along the airport's long road-marking atlas.
- Keep geographic anchors for any remaining split marking objects in the original MSFS mesh frame (raw placement scale), while keeping the local OBJ vertices in the X-Plane-adjusted frame (`drawn_scale`). The two scales serve different coordinate transforms and must not be interchanged.
- Estimate open Bezier dead-end tangents from the ordered first/last samples of the source centreline rather than from a nearest-point search or the chord to the next fitted anchor. This prevents a later branch near a hairpin from hijacking the endpoint tangent, while limiting handle reach to one third of the local fitted span and leaving interior handles and closed loops unchanged.
- Add CLI parser tests, KTX2 path-quarantine coverage, a near-crossing dead-end tangent regression, and a road-object source-origin regression.

Validation: source inspection, `git diff --check`, patch-application checks, and ZIP integrity checks. Cargo compilation and tests were not run because `cargo`, `rustc`, and `rustfmt` are unavailable in this environment.

## 0.7.177 — merge coincident yellow/black ground-line layers and prevent endpoint curls

- Detect physically coincident painted-ribbon components across separate meshes/materials using their measured centreline, width, length and bounds. This is geometry-based and does not rely on material names, airport names, GUIDs, or a hand-maintained list of known markings.
- When a classified line has a coincident overprint/backing layer, crop both source textures, bake each glTF material's base-colour tint into its crop, composite the yellow appearance over the black backing into one LIN texture, emit one shared line path, and consume both sets of source triangles. This prevents the backing surface from falling through to a duplicate `.pol` or OBJ surface. If a two-texture composite cannot be made, retain one usable line crop while still consuming the coincident backing geometry so it cannot be emitted twice.
- Detect and recover coincident layers by physical centreline, width, length and bounds across separate meshes/materials. No line names, airport identifiers or hand-maintained examples are required. Apply this to the generic MSFS 2024 projected-ground path and dedicated GE04/GE05/GE06 line paths; compact glyphs, arrows, stop positions and unrelated polygons remain outside the line-candidate set.
- Keep temporary source crops private to the composite operation, removing unused temporary `.lin` and PNG assets while preserving any identical asset already referenced by another emitted line.
- Tighten open Bezier endpoint handles from 1.5 times to one third of the adjacent endpoint segment. Lateral and backward handle components remain removed; interior split-node handles and closed loops are unchanged.
- Add source-level regression coverage for geometry-only coincident-layer detection, material tint baking, alpha compositing and endpoint handle bounds.

Validation: `git diff --check`, patch-application checks, and ZIP integrity checks. Cargo compilation and tests were not run because `cargo` and `rustc` are unavailable in this environment.

## 0.7.176 — prevent outward curls at open Bezier line endpoints

- Constrain the two free-end Bezier handles of open `.lin` paths to the local endpoint segment direction. Remove lateral components and components pointing backward through the endpoint, which could create small hooks or curls beyond the painted line.
- Bound each endpoint handle to 1.5 times the adjacent endpoint segment length, preventing a long least-squares handle from swinging outside a short terminal segment.
- Leave interior Bezier handles, protected zig-zag split nodes, and closed-loop seams unchanged; only the free start/end handle records in WED's duplicated-anchor representation are adjusted.
- Add a regression test with deliberately curled start/end handles, checking alignment, forward direction, length bounds, and preservation of interior handles.
- Continue using the single cumulative `CHANGELOG.md`; no separate patch-notes or release-notes files are added.

Validation: source assertions, `git diff --check`, clean patch-application checks and ZIP integrity checks. Cargo compilation and tests were not run in this environment because `cargo` and `rustc` are unavailable.

## 0.7.175 — road-marking OBJ routing and gate-local L4xx curve stitching

- Route explicitly identified road-marking projected meshes (road + marking semantics, including the VHHH_ROAD atlas) directly to draped OBJ8 objects. This bypasses both generic `.pol` pavement output and generic `.lin` extraction for those road-marking resources, preserving complete shapes, material/texture identity and source UVs. Plain road/asphalt surfaces without marking semantics remain eligible for the pavement path.
- Partition VHHH D3xx/L4xx apron fragments by the nearest BGL parking name before endpoint stitching. Back-to-back stands such as L417 and L427 can no longer join simply because their fragments are nearby and share an atlas UV band. Components with ambiguous nearest-stand ownership are kept as OBJ rather than being arbitrarily assigned.
- Carry the assigned cargo-stand identity through merging and LIN writing, and prevent double-rail pairing across different stand identities.
- Permit a larger endpoint gap only inside the already isolated per-stand cargo stitch group, so short fragments belonging to the same stand can form one continuous curve without opening links to adjacent gates.
- Give cargo-gate curves a second bounded cubic Bezier fit and prohibit the generic polyline fallback for these components. If a valid cubic cannot be fitted, keep the source artwork as OBJ rather than silently exporting a chain of straight segments.
- Add regression coverage for road-marking semantic routing, preservation of ordinary road surfaces, and distinct nearest-stand attribution for back-to-back L417/L427 gate positions.
- Continue using the single cumulative `CHANGELOG.md`; no separate patch-notes or release-notes files are added.

Validation: source assertions, `git diff --check`, clean patch-application checks and ZIP integrity checks. Cargo compilation and tests were not run in this environment because `cargo` and `rustc` are unavailable.

## 0.7.174 — force WED split nodes at protected sharp corners

- Fixed a remaining sharp-zig-zag regression: fitted spans could meet at a protected corner with nearly mirrored handles, causing the span combiner to merge the corner into one ordinary Bezier node. Handle similarity is not sufficient evidence that a source corner is smooth.
- Added an explicit forced-corner list to Bezier span combination. Protected corner anchors are encoded using WED's three-record split-node representation, while genuinely smooth, unprotected joins continue to use a single ordinary node.
- Added a regression assertion for a protected corner with mirrored handles, and retained the end-to-end sharp-zig-zag assertion that verifies all real bends remain represented.

## 0.7.173 — retain sharp zig-zag corners through Bezier fitting

- Fix the remaining zig-zag fitting regression where the corner detector found the real bends, but the fitter later collapsed or merged them into a smoothed chord. The global straightness shortcut is now allowed only when no significant protected corner was detected.
- Reuse the protected corner indices from the simplified source path as Bezier span boundaries. The previous second detection pass ran after neighbouring samples had been smoothed and could lose alternating corners even though their original anchors were deliberately protected.
- Keep the 0.7.170 cross-section-width correction, 0.7.171 adjacent-leg corner detection and corner-preserving smoothing, connected-boundary route order, UV mapping, and ground draping unchanged.
- Retain the single cumulative `CHANGELOG.md`; no separate release-note or patch-note files are added.

Validation: source assertions, `git diff --check`, clean patch-application checks and ZIP integrity checks. Cargo compilation and tests were not run in this environment because `cargo` and `rustc` are unavailable.

## 0.7.172 — sharp zig-zag test type-inference compile fix

- Explicitly type the zig-zag regression fixture's `fitting_tolerance` as `f32`, matching the geometric fitter and making `.max()` / `.clamp()` unambiguous to Rust's type inference.
- No geometry thresholds or runtime line-conversion behavior change in this compile-only correction.
- Keep the single cumulative `CHANGELOG.md`; no separate patch-notes or release-notes files are added.

Validation: source assertions, `git diff --check`, clean patch-application checks and ZIP integrity checks. Cargo compilation and tests were not run in this environment because `cargo` and `rustc` are unavailable.

## 0.7.171 — preserve every sharp zig-zag corner during Bezier fitting

- Fix sharp-corner detection to compare adjacent path legs at each simplified vertex. The previous two-sample look-ahead could hide alternating zig-zags because every-other vertices were nearly collinear, so no corner split was generated and the Bezier fitter exhausted its error budget.
- Detect all interior corners, including the first and last bends, using a bounded geometric-deviation threshold after RDP simplification. The same detected corners are protected from smoothing and used as Bezier span boundaries.
- Remove the old three-index candidate clustering and two-index boundary margins that merged nearby genuine bends or omitted end-adjacent corners. Small triangulation deviations remain suppressed by the simplification and minimum-deviation thresholds.
- Preserve the 0.7.170 cross-section-width correction, connected-boundary path ordering, source UVs/triangles, ground draping, and the single cumulative changelog.
- Add/retain regression coverage for the sharp zig-zag path, its measured width, corner retention, and bounded Bezier representation.

Validation: source assertions, `git diff --check`, clean patch application and ZIP integrity checks. Cargo compilation and tests were not run in this environment because `cargo` and `rustc` are unavailable.

## 0.7.170 — sharp-ribbon cross-section width correction

- Keep connected-boundary reconstruction as the authoritative source of centreline point order, so sharp zig-zag branches cannot be reconnected by sorting UV stations.
- Correct width measurement for sharply bending ribbons: equal-arclength resampling of the inner and outer boundary rails can pair different physical stations because their path lengths differ around bends. When a coherent longitudinal UV chart is available, use its locally matched UV cross-sections for the width measurement only; retain the boundary-derived centreline unchanged.
- Accept the UV-derived width only when it is finite, within the supported line-width range, and reasonably consistent with the boundary estimate. Otherwise retain the boundary estimate. This preserves a safe fallback for mirrored, repeated or unsuitable atlas charts.
- Keep source Y ignored, exported lines draped, and source triangles/UVs unchanged.
- The existing `sharp_zigzag_ribbon_uses_boundary_order_without_cross_branch_shortcuts` regression now also checks that the actual cross-section width remains approximately 0.20 m while preserving the ordered zig-zag path.

Validation: source assertions, `git diff --check`, patch-application checks and ZIP integrity checks. Cargo compilation and tests were not run in this environment because `cargo` and `rustc` are unavailable.

## 0.7.168 — projected-ground line extraction compile fixes

- Pass the recovered centreline as a borrowed slice to the sustained-curvature classifier, matching its `&[[f32; 2]]` parameter and avoiding an unnecessary move of the `Vec`.
- Remove a redundant second insertion of the generic line-writer's consumed triangles. The consumed set is already moved into `generic_consumed` before gate-label and stop-marking triangles are added; removing the later read fixes the use-after-move while preserving the exact residual-triangle set.
- Keep the single cumulative `CHANGELOG.md` as the sole release/patch history document.

Validation: source assertions, `git diff --check`, patch-application verification and ZIP integrity checks. Cargo compilation and tests were not run in this environment because the Rust toolchain is unavailable.

## 0.7.167 — cumulative notes, selectable log, GE06 cargo curves, and general projected LIN extraction

- Consolidate release and patch history in this cumulative `CHANGELOG.md`. New releases no longer create separate `PATCH-NOTES-*` or `RELEASE-NOTES-*` files; the archive carries one history file.
- Enlarge the application window and log panes. The macOS conversion log has a 560 px maximum, validation/inspection logs have a 600 px maximum, and the multiline selectable editor scrolls while a selection is dragged beyond its visible edge. The displayed text is disposable, and Copy all log remains available. The Windows read-only output box gains additional vertical space and retains its native vertical/autoscroll behaviour.
- Reduce redundant centreline samples before cubic fitting with a bounded 4.5–10 cm Ramer–Douglas–Peucker tolerance. If a valid classified ribbon exceeds the cubic-span budget, emit its measured centreline as a simplified polyline `.lin` instead of retaining the curve as OBJ. Double-line midpoint paths use the same bounded fallback with a 5–12 cm width-scaled tolerance; ordinary fallback paths use 5–14 cm. Source triangles and UVs are untouched.
- Recover fragmented D3xx/L4xx cargo-apron curves: queue narrow, opaque, non-arrow/non-glyph fragments inside the BGL stand neighbourhood, stitch only through reciprocal endpoint and matching-UV checks, and promote only stitched paths with sustained smooth curvature. Isolated straight pieces, stop bars and gate artwork remain OBJ.
- Apply conservative shared-atlas ribbon analysis to generic near-planar projected meshes before the pavement/marking fallback. This supports MSFS 2024 scenery whose line meshes/materials do not use VHHH-specific GE names: successfully cropped opaque line islands become `.lin`; unconsumed pavement remains `.pol` and residual marking artwork remains OBJ. Tight U-shaped ribbons can qualify from their measured curved path even when their global PCA footprint is nearly square, while broad glyphs, arrows and split arrow shafts retain their OBJ safeguards.
- Extend the shared-atlas classifier's safety checks to keep named runway-number artwork, named arrows, arrowhead fragments, flares and directional-arrow profiles out of the general LIN path.
- Expand D3xx/L4xx cargo-zone fragment admission to include narrow, locally straight or topologically incomplete pieces whose full medial centreline cannot be recovered in isolation. A cargo-only PCA endpoint chord lets such fragments participate in joining but never exports alone; the cargo stitcher permits different longitudinal UV spans only when the cross-stroke atlas band matches. Endpoint proximity, opposing tangents, reciprocal unique-nearest matching, width agreement and a measurable curved joined path are still required. Isolated straight bars and arrow artwork remain OBJ.
- Allow joined line chains to survive Bezier-span-budget failure because the writer now has a measured, bounded RDP polyline fallback. This recovers remaining L4xx apron curves without turning the whole component into a dense sequence of triangulation vertices.
- Add a geometry-first fallback for ordinary projected MSFS 2024 ground meshes with generic names. It requires an opaque narrow ribbon, a recoverable centreline, a strongly line-like physical envelope and coherent longitudinal UVs; only successfully cropped components become `.lin`, while remaining pavement retains `.pol` and residual artwork remains OBJ.
- Refine centreline RDP conditioning to 4.5–10 cm before cubic fitting, retaining endpoints and leaving source mesh/UV data untouched. The wider bound removes more triangulation-scale nodes before Bezier fitting without changing the source ribbon.
- Add a spatial split-arrowhead guard to the generic classifier so detached arrow shafts remain OBJ even when mesh/material names are generic.
- Increase the macOS conversion log pane to 460 px and use a multiline selectable text editor with native drag-selection autoscroll; keep the Copy all log action. Fold validation and inspection logs into the same larger scrollable control.
- Add regression coverage for generic projected MSFS 2024 straight and tight U-shaped ribbons, D3xx/L4xx stand-name scoping, relaxed cargo-only UV stitching, progressive cargo-curve detection and bounded centreline simplification.
- Keep closed annular line components out of the open-endpoint cargo stitcher. Their dedicated closed-ring Bezier and repeating-atlas-texture path remains unchanged, avoiding accidental joins to adjacent cargo-apron fragments.

Validation: source inspection, focused regression additions, patch-application checks and ZIP integrity checks. Rust compilation and Cargo tests were not run in this environment because `cargo` and `rustc` are unavailable.

## 0.7.166 — radius-based GE06 duplicate-vertex welding and regression updates

- Replace rounded 2 mm grid-key matching with a true 2 mm X/Z radius weld. Each incoming point searches its own and neighbouring spatial cells and reuses the nearest representative within tolerance, so sub-millimetre duplicates cannot split merely because they straddle a quantization boundary.
- Apply the same weld to both planar triangle topology and UV cross-section point aggregation. Source Y remains ignored; source triangles, UVs and vertex positions remain unchanged in exported OBJ artwork.
- Count each source vertex once during UV aggregation and sort recovered UV points deterministically before pairing cross-sections. This prevents duplicated triangle references and hash iteration order from changing the recovered path.
- Update the repeated-face regression: a duplicated triangle is removed from analysis, leaving the true single ribbon boundary (one loop) and remaining eligible for line classification.

Validation: source-level inspection, patch-application checks and ZIP integrity checks. The two reported failing tests are specifically addressed, but Cargo tests and compilation were not run here because `cargo` and `rustc` are unavailable in this environment.

## 0.7.165 — GE06 topology borrow compile fix

- Avoid the recurring E0382 partial-move error by borrowing `&topology.positions` instead of moving the position `HashMap` out of the topology structure.
- Keep the topology intact while boundary-cycle extraction borrows it; no map clone or geometry behavior change is introduced.
- Preserve the 0.7.163 duplicate/non-manifold ribbon recovery, Y-independent ground-line analysis, draped LIN output and OBJ safeguards.

Validation: source inspection and patch/package integrity checks. Rust compilation and Cargo tests remain unverified here because `cargo` and `rustc` are unavailable.

## 0.7.164 — GE06 topology ownership compile hotfix

- Fix Rust E0382 in `marking_open_boundary_midline`: calculate the owned boundary-cycle list while `topology` is still borrowed, then move `topology.positions` after that borrow has ended.
- This is an ownership/order-only compile fix. It does not change the 2 mm X/Z welding, duplicate-face removal, UV-paired centreline recovery, source-elevation handling, draped LIN export, or OBJ classification safeguards introduced in 0.7.163.

Validation: source-order and patch/package integrity checks. Rust compilation and Cargo tests remain unverified in this environment because `cargo` and `rustc` are unavailable.

## 0.7.163 — recover duplicated/non-manifold GE06 ground ribbons

- Remove the false topology inhibitor that rejected otherwise valid GE06 line ribbons when duplicated faces or near-coincident vertex copies produced non-manifold edge counts. Ground-marking geometry is welded for analysis at 2 mm in X/Z only; source Y, original triangles and source UVs are not rewritten.
- Recover open-ribbon centrelines from paired vertices across the strip, ordered along the atlas's dominant UV axis. This avoids pairing unmatched boundary chains by perimeter distance when a duplicated/overlapping triangle skin introduces T-junctions. A conservative gap check rejects wrapped or unrelated UV sequences rather than inventing a connecting line.
- Resolve remaining degree-four planar boundary junctions by pairing the straightest incoming/outgoing edge continuations. Apply normalized planar topology to area, perimeter, boundary-loop and projected-fill measurements.
- Keep ignoring source vertex elevation for ground-line analysis; recovered DSF lines remain draped over terrain. The 0.7.161 D3xx/L4xx diagnostic OBJ override stays disabled. OBJ safeguards remain for runway numerals, arrows, gate labels, stop-position markings, blended artwork and ambiguous glyphs.
- Add a regression using the supplied 74-vertex/92-triangle OBJ: verify all 26 UV-paired stations, an approximately 0.20 m width, the full curved path and Bezier eligibility; then add a 0.1 mm duplicate skin with large varying Y offsets and verify the same LIN candidate is recovered.

Validation: source inspection, standalone numerical checks against the supplied 74-vertex/92-triangle OBJ geometry, and package/patch integrity checks. Rust compilation and Cargo tests were not run because `cargo`/`rustc` are unavailable in this environment. A fresh VHHH conversion and WED/X-Plane inspection are still required.

## 0.7.162 — restore cargo-apron ground lines to LIN extraction

- Remove the 0.7.161 D3xx/L4xx diagnostic override that forced GE06 line candidates in the cargo-apron area back into textured OBJ artwork. These candidates now use the same centreline, Bezier-fit and atlas-crop pipeline as other GE06 lines.
- Explicitly document and regression-test that source vertex elevation is ignored during ground-line analysis: only mesh-local X/Z defines the path. The exported DSF line uses geographic longitude/latitude and is draped over the underlying X-Plane ground.
- Preserve the existing OBJ safeguards for runway numbers, directional arrows, gate labels, stop-position artwork, transparent/blended artwork and uncertain glyphs.

Validation: source/package checks only. Rust compilation and Cargo tests could not be run because the Rust toolchain is unavailable in this environment. A fresh VHHH conversion and X-Plane/WED inspection are still required.

## 0.7.161 — keep all cargo-apron line fragments as diagnostic OBJs

- Fix the D3xx/L4xx cargo-apron diagnostic leak: short or locally straight-looking GE06 line fragments inside the BGL-derived cargo zone are now routed to OBJ too.
- The 0.7.160 per-component curvature test could reject a short segment from a larger curved stroke and leave it eligible for LIN; the diagnostic now uses cargo-zone membership for every already-classified GE06 line candidate.
- Preserve paired double-line rails together, even when one rail/fragment looks straighter in isolation.
- Log curved candidates separately from short/straight-looking fragments and paired companions.
- Add a regression test for the short D306-area straight-looking fragment, while confirming an outside line remains eligible for LIN.

## 0.7.160 — route D3xx/L4xx cargo-apron curves to OBJ for diagnosis

- Inspect the airport BGL parking records and derive the cargo-apron diagnostic zone from stand names D3xx and L4xx and their geographic positions. The zone includes a margin equal to the largest matching stand radius plus 24 m.
- Route curved GE06 line candidates with source vertices inside that zone to the existing residual OBJ path, preserving their source mesh triangles and atlas UVs. Straight candidates within the zone remain eligible for .lin export.
- If a targeted curve is one rail of a detected double-line pair, route both rails to OBJ so the pair cannot be split between OBJ and LIN.
- Add regression tests for BGL stand-name matching, BGL-derived geographic bounds, curved-path detection, and straight/corner rejection.

Validation: BGL record inspection, source-level checks and ZIP integrity. Cargo/rustc are unavailable, so Rust compilation and tests were not run.

## 0.7.159 — restore 0.7.133 curve recognition; failed curves remain OBJ

- Restore the 0.7.133 GE06 curve candidate classifier. Remove the later position-connected UV-seam curve promotion, short provisional fragment linking and broader open-smooth-curve promotion so only the earlier 0.7.133-recognised candidates enter the curve writer.
- Keep the 0.7.133 12-span error-driven cubic Bezier fitter; no 32-span GE06 override, RDP polyline fallback or dense LIN fallback is used.
- If an annular, paired-double or single curve cannot be fitted, or its source atlas texture/line asset cannot be produced, leave its source triangles unconsumed so they remain in the residual OBJ artwork.
- Double-line curve fitting is checked before texture assets are written. Missing rail crops or failed crop composition no longer trigger synthetic stripe textures; both original rails remain OBJ.
- Retain the later KTX2/GLTX safeguards, GUI/log functionality, object/material/pavement handling and all non-curve modules.

Validation: source comparison and ZIP/patch integrity checks. Cargo/rustc are unavailable in this environment, so Rust compilation and tests were not run.

## 0.7.158 — 0.7.135 curve fitter rollback

- Restore the 12-span cubic Bezier fitter for ordinary and GE06 curves. Remove the GE06 32-span override and RDP polyline fallback; curves that exceed the fitter budget remain OBJ artwork.
- Preserve the 0.7.157 line/texture/object pipeline, including the 0.40 m standalone GE06 path cutoff and bounded KTX2/GLTX processing.

## 0.7.157 — restore 0.7.139 line generation while retaining image safeguards

- Restore `src/objects.rs` line extraction, GE06 candidate classification, Bezier fitting, line joining, and line-feature projection/export from 0.7.139. This restores the 32-span GE06 cubic fitter and its bounded measured-polyline fallback instead of forcing all GE06 paths into dense no-Bezier vertex chains.
- Restore `src/xplane/dsf.rs` endpoint merge policy from 0.7.139, including the original continuation threshold, so later endpoint-joining changes do not create or split line curves differently.
- Keep later non-line functionality from 0.7.156, including KTX2/GLTX signature detection and quarantine, bounded reads/decodes, queued image workers, conversion timeouts, compile fixes, GUI log improvements, and current object/material/pavement processing.
- Keep path-aware timeout wrappers in painted-line texture conversion, GE06 line-atlas reads, night/decal/alpha probes, jetway texture processing, and final planned-texture writes.

Validation: source comparison and ZIP integrity checks only. Cargo/rustc were not available, so no Rust build or tests are claimed.

## 0.7.156 — image-worker Condvar compile hotfix

- Fix `Condvar::wait` handling: it returns a `MutexGuard` directly, not a tuple.
- Remove the unused module-level `Instant` import.
- Preserve all 0.7.155 image queue, KTX2 quarantine, and GE06 measured-polyline behavior without runtime policy changes.

## 0.7.155 — GE06 measured LIN paths and faulty-KTX2 quarantine

- Temporarily disable cubic Bezier controls for all VHHH GE06 custom lines. Emit the extracted dense mesh centreline as a non-Bezier `.lin` instead, so no fitted or mirrored handle can pull a taxiway-to-bay curve into the wrong place. This includes open lines, paired double lines and annular markings. The exact reversal at the WED sample near 22.308348883, 113.912068160 is therefore retained as measured polyline geometry.
- Tighten same-definition LIN endpoint merging: clear smooth continuations can still join across export seams, while sharp taxiway/bay junctions remain separate and cannot create a new split Bezier after source checks.
- Quarantine malformed or unsupported KTX2 by its own path after fast decode/conversion failure. Detect KTX2 by its 12-byte file signature as well as `.ktx2` extension, so misleading suffixes (including `.gltx`) are handled. A timeout trips the conversion-wide KTX2 circuit breaker because a native decoder worker may remain blocked.
- Check encoded source size before reading: KTX2 is capped at 512 MiB and other source images at 1 GiB. Keep the 30-second per-image worker deadline and eight-abandoned-worker safety cap.
- Add regression coverage for the measured GE06 polyline export, VHHH cusp, sharp same-definition junctions, and path-local malformed-KTX2 quarantine.

Rust compilation/tests were not run in this environment because Cargo/rustc are unavailable. The release archive is checked separately for ZIP integrity.

## 0.7.154 — queue image conversion instead of dropping textures under concurrency

- Fix the four-worker contention path: parallel texture jobs now wait on a condition variable for a free worker slot instead of returning `WorkerLimit` immediately.
- Releasing a worker slot (normal completion, spawn failure, or caller timeout) wakes queued conversions. The 30-second per-image timeout and eight-abandoned-worker safety cap remain in place.
- This prevents ordinary PNG/DDS conversions from being skipped merely because four other images are being processed, which could leave an OBJ `TEXTURE` reference pointing to a file that was never written.
- Preserve the 0.7.153 compile fixes, KTX2 watchdog/quarantine behavior and WED cusp fallback.

## 0.7.153 — compile fixes for the KTX2 watchdog release

- Fix `convert_source_with_timeout`: `run_image_operation` already unwraps the closure's `Result`, so its success arm receives the converted `(Converted, Option<Night>)` tuple and now returns `Ok(result)` directly.
- Fix the KTX2 metadata test's ambiguous integer type by declaring its header values as `u32` before calling `to_le_bytes()`.
- Retain the 0.7.152 bounded KTX2 image-operation timeout/quarantine and GE06 WED cusp fallback changes.

## 0.7.152 — KTX2 no-retry watchdog and GE06 cusp fallback

- MaterialLib texture probing now performs file read + decode under one 30-second per-image deadline and quarantines a timed-out source path.
- A timed-out KTX2 disables subsequent KTX2 transcoding for the current conversion, allowing DDS/PNG alternatives and unrelated images to proceed.
- Decoder worker slots are released immediately on timeout; abandoned workers are tracked and bounded to prevent repeated KTX2 stalls from exhausting the conversion.
- A near-180-degree split-Bezier cusp is emitted as a non-Bezier `.lin` instead of a Bezier that can disappear in X-Plane. Added a regression using the WED vertex at 22.308348883, 113.912068160.

## 0.7.151 — KTX2 planning and per-image decode watchdog

- Remove full KTX2/Basis transcoding from `output_extension` and decal alpha planning. The filename extension and alpha capability are determined from the KTX2 header and metadata, so planning cannot hang before the 30-second image conversion deadline starts.
- Wrap every `decode_within` call in a dedicated 30-second worker deadline. This covers MaterialLib probing, ground-texture catalog scans, decal validation, emissive classification, line-atlas loading and GUI thumbnail decode, not only the final planned-texture writer.
- Put early painted-line source conversion under the same 30-second per-image deadline; on failure it logs the filename and uses the existing generated line-texture fallback.
- Limit detached decoder workers to 16, preventing repeated codec hangs from spawning an unbounded number of threads.
- Reject KTX2 dimensions above 32,768 and mip payloads above 512 MiB before large allocations/transcodes.
- Rust compilation/tests are not claimed in this environment; source-level checks and ZIP integrity only.

## 0.7.150 — per-image timeout and GE06 crop compatibility

- Separate UV crop identity from physical-width compatibility for perpendicular ribbons. Perpendicular taxiway/bay markings may share the same repeated crop; the geometric seam-cross-section test rejects the side-connection. Parallel thin/wide markings remain incompatible, preserving the physical-to-UV scale safeguard.
- Add a hard 30-second deadline around each planned texture-image conversion. A timed-out or failed image is reported and skipped while the rest of the texture plan continues; log the image filename at start, completion and failure.
- Keep the 10-minute GUI whole-job no-output watchdog as a distinct fallback for hangs outside individual image conversion.
- Rust compilation/tests were not run because Cargo/rustc are unavailable in this environment.

## 0.7.149 — GE06 seam geometry, Bezier direction guard and stalled-job timeout

- Reject position-connected GE06 UV seams unless the shared edge is a cross-section for both source ribbons. This catches side-connected taxiway branches that can pass an opposing-tangent-only test.
- Validate geographic Bezier handles against the direction of their adjacent path segments after the X/Z-to-longitude/latitude transform. If a handle points backwards, retain the complete sampled line as a non-Bezier `.lin` instead of allowing a malformed curve to disappear or fold back.
- Keep longitude/latitude explicit and transform anchors and handles through the same function; the existing axis-order regression remains in place.
- Add a 10-minute no-output watchdog to macOS and Windows GUI jobs. A stalled CLI child is terminated and the log explains that the last texture/model should be checked. Any new output resets the watchdog.
- Rust compilation/tests were not run because this environment has no Rust toolchain.

## 0.7.148 — GE06 line width and texture-crop selection

- Correct the GE06 UV-seam logic so primitive order cannot select a thin adjacent atlas strip as the repeating texture for a wider painted line. Sort candidate islands by their measured cross-stroke UV band before choosing the common crop.
- Check the physical ribbon width against the cross-stroke UV span, rejecting joins that would collapse different-width source markings onto one texture crop.
- When separate path fragments do merge, select the widest compatible source crop rather than the first encountered fragment. Keep UV bounds local to that crop; do not union across atlas cells.
- Add regression fixtures for thin/wide same-material strips and order-independent crop selection.
- Validation is source/packaging only; Rust compilation and tests were not run because this environment has no Rust toolchain.

## 0.7.147

- Recover GE06 curves split into unequal-length UV islands when each primitive restarts at the same along-stroke atlas coordinate. Compare physical metres-per-UV-unit instead of requiring the islands to have nearly identical UV spans.
- Keep the existing cross-stroke band, texture/material group, physical seam, endpoint-tangent and branch safeguards; mismatched UV density or non-periodic translated crops remain separate.
- Add regression coverage for physically proportional UV spans and rejection of mismatched UV scale.
- Rust compilation/tests were not run because this environment has no Rust toolchain.

## 0.7.146

- Fix the GE06 junction-guard compile errors: compare seam lengths and width limits in `f64`, make the split-arrow regression fixture's vertex list mutable before appending the separate arrowhead, and remove unused imports / unnecessary mutability from the perpendicular-junction fixture.
- No production routing or geometry thresholds changed beyond making the existing seam-length comparison type-correct.
- Rust compilation/tests were not run because this environment has no Rust toolchain.

## 0.7.145

- Before recovering a GE06 curve across position-connected UV islands, require the islands to form one simple open chain, share only short end-cap seams, and meet with opposing outward centreline tangents. This prevents a taxiway-to-bay T-junction from being mistaken for one continuous curved ribbon before the ordinary endpoint joiner runs.
- Add regression coverage for both a valid two-island curved seam and a perpendicular, side-connected taxiway/lead-in seam.
- Rust compilation/tests were not run because this environment has no Rust toolchain.

## 0.7.144

- Prevent perpendicular taxiway junctions from merging a bay lead-in into the main taxiway marking; require opposing outward endpoint tangents for continuous line seams. Add a regression test for the shared-material/shared-UV T-junction case.

## 0.7.139

- GE06 compound curves receive a larger bounded Bezier fit budget; successful polyline fallbacks are logged at INFO.
- macOS Convert, Validate and Inspect logs are selectable and include a Copy all log button.

## 0.7.124 — shared apron headings and polygonal taxiway joins
- Resolve zero rotations from the full raw MSFS apron outline before any split/clipping, and store the resulting angle in the neutral model. The same stored heading drives apt.dat pavement rows and projected apron-ground texture UVs; already-split model pieces use the shared parent-frame/outline fallback when needed. Explicit non-zero BGL rotations remain authoritative.
- Keep the inferred heading in separate pavement groups so adjacent aprons with different texture orientations are not merged. Add tests for BGL D0 outline parsing, split-piece parent frames, final apt.dat serialization and matching `.pol` UV orientation.
- Remove synthetic parking-position discs: parking radii describe aircraft size, not source pavement geometry. Keep real taxiway lead-in quads, miter triangles at bends and flat-sided convex-hull patches at branches; straight continuations get no join patch.
- Restrict GE06 closed-circle extraction to the verified VHHH pmm3 component's exact 104-triangle topology and atlas crop. Other closed ribbons remain OBJ artwork rather than becoming unwanted LIN circles.
- Rust compilation/tests were not run because this environment has no Rust toolchain.

## 0.7.123 — closed annular LIN seams and VHHH pavement headings
- Convert GE06 annular Bezier paths from open endpoint pairs to a cyclic seam representation, set the DSF closed-line flag, and remove the repeated closing point; preserve split Bezier handles at the seam and use a closed sampled polyline only as the safe fallback.
- Add cyclic Bezier and DSF round-trip regressions for closed lines.
- Confirm from the linked VHHH.bgl that all ten 0xD0 apron records have zero explicit rotation but valid, distinct outline axes; retain geometry-based heading inference, log each inferred heading, and add coverage for the ten measured axis/heading pairs.
- Rust tests were not run because no Rust toolchain is installed in this environment.

## 0.7.122 — crop-safe curved line seam joins
- Make UV compatibility independent of the arbitrary sign of a component's PCA axis, allowing continuous curved fragments to join even when their local principal directions point oppositely.
- Permit along-stroke UV translations only when they are integral repeats of a comparable crop period; reject unrelated atlas crops even when material and cross-stroke UV bands match.
- Keep one canonical source UV crop after a successful join, and add direct regression coverage for different crops, repeated translations, and curved Bezier seams.
- Cargo compilation/tests were not run because this environment has no Rust toolchain.

## 0.7.121 — pavement compile hotfix
- Cast the computed PCA pavement heading from `f64` to the required `f32` return type.
- Complete the four pavement test `TaxiNode` initializers with `..Default::default()` so the new `kind` and `reverse` fields are populated.
- No production routing, heading formula, geometry, texture, or line-joining logic changed.

## 0.7.118 — compile hotfix
- Fix annular texture crop reference level for `image 0.25` (`crop_imm(image, ...)`).
- Remove unused `mesh_index` local from line merge. No behaviour changes.

## 0.7.117 — recognise the actual GE06 pmm3 annulus and avoid repeated atlas scans

- Inspect the supplied `VHHH_GE06_pmm3_atlas_objects_01141.obj`: its 108 vertices and 104 triangles form one UV-connected component with two concentric physical boundary loops (inner radius about 21.764 m, outer radius about 22.964 m, width about 1.200 m). The UV chart is one narrow U strip (`0.00231..0.06439`) and a repeated V range (`-1.67969..2.66797`, 4.34766 tiles per semicircle), not two independent UV islands.
- Detect this ring directly from the already-built UV-connected component once its physical boundary has two circular loops. Remove the additional full-mesh position-connectivity pass; it was redundant for this exact topology and expensive on the large GE06 atlas.
- Crop one exact U-by-one-V texture tile containing both rails, and set the one-LIN repeat to circumference divided by twice the measured V repeat count (about 16.16 m). Emit one closed LIN feature and consume all 104 source triangles before residual OBJ export.
- Use the annular recogniser's precomputed radial midline and width directly in the LIN writer. Do not send a square/circular component through the generic PCA centreline extractor, which has no unique principal axis for a circle.
- Tighten the ring Bezier fit tolerance to 0.12 m (bounded cubic spans), while keeping the 64-point radial sampling internal and not exporting those samples as ordinary vertices.
- Remove a repeated GE06 mesh-position connectivity pass and avoid scanning every UV island for each geometric component. The earlier experimental per-pixel full-triangle UV unwrapping from 0.7.111/0.7.112 remains reverted. Also spatially index arrowhead candidates so component checks remain local.
- Add a regression for the actual one-UV-component/repeated-V topology, one texture tile, 16.16 m repeat, 1.2 m width, 140.5 m circumference, and one closed Bezier LIN candidate.
- All unrelated arrow OBJ, one-LIN double-line, white marking, VHHH_ROAD OBJ, pavement-only polygon, and runway-blue-light behavior is carried forward from 0.7.116.

## 0.7.116 — accept curved double rails with tangent-dominant offset

- Fix cross-primitive curved double-line pairing when parallel rails are translated partly along the local tangent near an open end. The previous minimum-nearest-separation threshold rejected an otherwise valid pair even when mean spacing, separation spread, maximum separation, and tangent alignment all passed.
- Lower only the minimum instantaneous separation floor from 55% to 15% of the expected rail-gap threshold. The other geometric consistency checks remain unchanged, and texture group, material index, and animation-part identity are still mandatory.
- Preserve the 0.7.115 output contract: a recognised double-line marking becomes one `.lin` feature with a combined two-rail texture; it is not split into two `.lin` features and neither rail may fall back to OBJ.
- No changes to GE06 circle recovery, UV unwrapping, single-line texture selection, Bezier fitting, or light handling.

## 0.7.115 — one LIN feature for each double-line marking

- Collapse every geometrically verified double-rail pair into exactly one `ProjectedLineFeature`, one shared `.lin` definition and one centreline path. If Bezier fitting returns multiple disjoint span groups, join those groups in the same path with a straight connector while retaining every valid WED/Bezier control-handle record.
- Compose both source rail UV crops into one cross-track texture: first rail, transparent gap, second rail. The generated `.lin` draws both stripes around the single centreline.
- Once a pair is recognised, consume both rail components before texture/curve fallback. A bad curve fit becomes a best-effort polyline `.lin`; a crop failure uses the available rail crop or a generated two-stripe fallback. Neither rail is allowed into OBJ residual output.
- Keep pairing restricted to exact texture group, material index and animation part. Single-line candidates remain on the existing independent route.
- Based on the 0.7.113 rollback source; experimental 0.7.111/0.7.112 GE06 UV unwrapping and its performance regression remain reverted.

## 0.7.114
- Export paired double-line markings as one `.lin` definition and one centreline path with a combined two-rail texture.
- Pair rails only within the same texture group, material and animation part; preserve source UV crops and Bezier control handles.
- Once a double-line pair is recognized, consume both rail meshes so neither can fall back to OBJ. If Bezier fitting fails, emit a best-effort polyline `.lin` instead.

## 0.7.113 — revert GE06 UV-unwrapping regression; recover paired double lines as LIN

- Rebased on 0.7.110, reverting the experimental 0.7.111/0.7.112 GE06 position-connectivity and per-triangle UV-unwrapping changes that caused OBJ fallback growth and severe conversion-time regressions.
- Added a geometry-based parallel-rail pairing rule within the exact texture-group/material/animation-part boundary, including separate GLB primitives that share that identity. Both rails are routed to independent `.lin` features, each retaining its own original UV crop and texture scale.
- Paired rails are explicitly prevented from being endpoint-joined into one false U-shaped path. Genuine along-line fragments still use the existing endpoint/tangent and complete-UV-crop checks.
- Each rail is fitted with the existing bounded cubic Bezier fitter; no new recursive subdivision or dense node generation is introduced.
- Single lines are not promoted merely because another texture/material contains a nearby parallel stroke.

## 0.7.110 — recover circular painted lines across UV seams

- Add a position-connected component pass for dedicated GE04/GE05 painted-line source groups after restricting them to the same resolved texture group, material ID, and animation part.
- Use that geometric grouping to recover full smooth circular/curved ribbons even when UV discontinuities split each segment into separate atlas islands.
- Preserve the original UV-connected components for ordinary strokes and artwork fallback; only accepted smooth curves are promoted to full geometric components, avoiding blanket cross-UV joining.
- Track all triangles covered by a recovered curve so the same geometry is not also emitted as separate short line fragments or OBJ residue.
- Extend the square-UV circular-line regression to prove the UV graph is fragmented, the positional graph reconnects the loop, and the dedicated curve classifier accepts it.
- Leave the 0.7.109 blue-light filtering and unrelated GE06/GE07 artwork routing unchanged.

## 0.7.109 — square-UV circular curves and taxiway-blue preservation

- GE04/GE05 dedicated circular painted-line routing now uses recovered centreline length, stroke width, and sustained smooth curvature directly. It no longer depends on the general ribbon/PCA aspect-ratio test, which rejected circular markings represented by square UV islands.
- Tightened the final blue code-102 runway-footprint shoulder margin from 10 m to 5 m. The runway half-width remains part of the footprint calculation; this still removes lights on the runway and immediate shoulder while preserving taxiway-edge lights just outside the shoulder.
- Retain the 0.7.108 GE06 curve and all-source runway-light handling.

## 0.7.108 — GE04/GE05 circular-line recovery and final runway-blue-light filter

- Route smooth, recoverable curved ribbons in the dedicated GE04/GE05 painted-line source layers to `.lin` without requiring an arbitrary UV-aspect ratio or a perfectly closed boundary. This covers full circular edge ribbons and smooth arcs split at a mesh seam; the mixed GE_NUM glyph atlas is unchanged.
- Apply a final code-102 runway-footprint sanitation pass to all emitted line features, including painted lines, taxi-path edge flags, and apron light strings. It clears only the blue light attribute and preserves the underlying line marking.
- Use a 10 m runway safety margin for the final pass so blue light rows on runway shoulders are caught; blue rows outside the runway footprint remain intact.
- Add regression coverage for square-UV circular line components and final code-102 suppression across output sources.

Validation: source changes and static checks only; Rust compilation/tests are not run when the Rust toolchain is unavailable.

## 0.7.107 — circular painted edges and runway blue-light correction

- Recover closed circular edge ribbons as `.lin` when their centreline is closed, smooth, sufficiently long relative to stroke width, and physically reconstructable. GE04/GE05 use this only in their dedicated painted-line texture groups; GE_NUM artwork is not affected. GE06's smooth closed-curve exemption no longer depends on the boundary-loop counter reporting exactly two loops.
- Keep compact hollow stencils and glyph artwork as OBJ: the circular-line path requires sustained smooth curvature, a narrow ribbon profile, and (for GE04/GE05) a line-like UV aspect.
- Prevent blue taxiway-edge light code 102 from being retained along runway geometry. Runway records now supplement runway-kind taxi paths when validating painted-line lights; runway geometry can validate centreline lights but cannot validate blue edge lights.
- Drop explicitly blue light strings when at least 80% of their sampled points lie inside the physical runway footprint. Blue taxiway-edge strings outside runway footprints remain unchanged.
- Add regression coverage for closed circular painted lines, angular stencil rejection, blue edge lines on runway paths, blue strings on runway records, and preservation of blue lights outside runways.

Validation: static source checks, Cargo manifest/lockfile consistency, build-script syntax and ZIP integrity only. Rust compilation/tests and an X-Plane scenery load were not run because this environment has no Rust toolchain.

## 0.7.106 — material-safe double-line recovery and exact texture crops

- Combine GE04/GE05 source meshes only within the exact texture group, material ID and animation part before line analysis, recovering edge/double-line pieces split across GLB primitives.
- Preserve the two rails of a double marking as two `.lin` paths. Do not join parallel rails into a single centreline.
- Only join endpoints when they use the same material/texture group and their complete UV crop rectangles match. This prevents different atlas cells from being combined into a wrong single/double-line crop.
- Resolve generated `.lin` textures from the triangle mesh material `baseColor` first, with the texture-group key as fallback. Crop exact UV bounds with no fixed neighbouring-texel padding; nearest-neighbour edge replication preserves sub-pixel single stripes.
- Keep existing GE06 arrow OBJ routing, Bezier fitting and bounded WED splitting, VHHH_ROAD OBJ routing, white marking routing and pavement-only `.pol` behavior.
- Add tests for two-rail double markings, exact crop selection, adjacent stripe exclusion, texture-crop-safe connection, and texture/material-preserving mesh combination.

Validation: static source, manifest, build-script and ZIP checks only. Rust compilation/tests and an X-Plane scenery load were not run because this environment has no Rust toolchain.

## 0.7.103 — GE06 arrow-region correction, same-material line joins, and pavement-only polygons

- Correct the GE06 arrow UV windows using the visible arrow pixel bounds in the supplied 2048×2048 atlas. The previous lower V boundary clipped the arrow shafts/tips; the updated per-arrow bounds cover the complete symbols while excluding the immediately adjacent gold rail.
- Recognise split arrow fragments when at least 20% of their triangle centroids fall in the atlas island. Atlas-identified arrows are OBJ artwork, and shaft/head fragments can be grouped into one object by the approximately 5.5 m physical extent.
- Combine source meshes only when both material ID and animation part match. Join close, direction-compatible line endpoints after that material-preserving combine, even when UVs cross a repeat/crop seam.
- Preserve the ordered centrelines of joined components instead of merging disconnected ribbon triangles and re-running the medial sampler. The original dense curve samples are fed to the existing Bezier fitter; failed joins leave the source line components intact.
- Enforce the pavement-only polygon invariant at the `.pol` writer and route every non-pavement projected marking residual to draped OBJ output. N24R/gate-label handling is unchanged.
- Add regression fixtures for the lower arrow tips, adjacent gold rail, same-material UV-seam joining, separate material rejection, and joining two curved halves while retaining Bezier handles.

Validation: static source checks, manifest checks, shell-script syntax and ZIP integrity only. Rust compilation/tests and an X-Plane scenery load were not run because this environment has no Rust toolchain.

## 0.7.102 — GE06 arrow atlas UV routing

Identify the two right-hand GE06 directional-arrow atlas islands by UV region, keep them out of `.lin` extraction, and emit the shaft/head components as distinct arrow OBJ clusters. GE04/GE05 classification and ordinary GE06 ribbons outside those UV regions remain unchanged.

## 0.7.101 — GE06 directional-arrow profile sampling

- Fix generic-name arrow geometry recognition by sampling densely near the final 2–15% of each component, capturing the shaft-to-head flare and pointed tip missed by the previous 90–92% cutoff.
- Apply the same bidirectional terminal shoulder/tip profile to both clean and unevenly triangulated arrowheads.
- Keep directional arrows as OBJ regardless of length; retain the ~5.5 m split shaft/head OBJ grouping and 7 m ordinary GE06 line fallback.
- Leave GE04/GE05 classification and curved-line extraction unchanged.

## 0.7.99 — GE06 arrows retained and grouped as OBJ

- Correct the arrow routing: directional-arrow geometry is never promoted to `.lin`, regardless of its total length.
- Use the approximately 5.5 m combined shaft-plus-arrowhead extent only to recognise and group a split arrow as one OBJ cluster. The pairing check requires an aligned, compact wedge at a shaft endpoint; unrelated nearby linework is not joined.
- Keep the 7 m GE06 smooth-curve recovery rule for ordinary painted ribbons. GE04/GE05 routing and runway-number/glyph safeguards are unchanged.
- Update regression tests for connected arrows, split arrows within one mesh, split arrows across meshes, and the requirement that both parts produce no `.lin` candidate and one shared OBJ cluster.

Validation: source inspection and packaging checks only. Rust compilation/tests and an X-Plane scenery load were not run because this environment has no Rust toolchain.

## 0.7.97 — GE06 length-based line routing

- Add a GE06-only physical length fallback based on the recoverable centreline and area/perimeter ribbon estimate. Curved ribbons with a measured ribbon length of at least 7.0 m can bypass the multi-contour artwork guard after compact stencil glyph checks have run.
- Treat directional arrows as painted linework when their recoverable path/ribbon length reaches 0.75 m. A qualifying line or arrow can remain `.lin` even when it overlaps a runway or sits in a gate approach area; the spatial OBJ fallback now applies only when the component does not pass its length limit.
- Keep explicit runway-number/designator identifiers and compact glyph geometry as OBJ artwork; leave GE04/GE05 classification unchanged. Short symbols and components without a recoverable centreline remain on the OBJ fallback.
- Add regression fixtures for runway-overlapping long lines, long curved ribbons, arrows within runway/gate context, separate arrowhead meshes, and compact hollow glyphs.

Validation: source inspection and packaging checks only. Rust compilation/tests and an X-Plane scenery load were not run because this environment has no Rust toolchain.

## 0.7.96
- Recover wider GE06 curved ribbons before the compact multi-contour glyph guard when their actual `.lin` centreline is available and shows sustained, distributed curvature.
- Stop treating every line near a gate as arrow artwork: gate proximity now also requires arrowhead/flare/profile geometry or a separately connected arrowhead, so ordinary curves near stands remain eligible for `.lin`.
- Keep hollow angular stencils and genuine direction-arrow components on the OBJ path; the widened curve exception is GE06-only and leaves GE04/GE05 routing unchanged.
- Add regression fixtures for wider closed curves, ordinary curved/straight lines near gate positions, and split-arrowhead shaft protection.
- Correct nearly square PCA envelopes in the compact-glyph guard by sorting the two projected extents before calculating aspect ratio; this avoids axis-orientation noise that could change GE04/GE05 classification.


## 0.7.94
- Fix GE06 multi-contour classification order: compact hollow runway stencils are protected as OBJ artwork before the strong curved-ribbon line recovery check.

# MSFS2XP 0.7.91

Route VHHH ground-marking layers by their actual BGL/GLB model identities. GE04 and GE05 now use dedicated ribbon extraction to produce custom `.lin` resources, with non-line artwork retained as OBJ. GE06 keeps its mixed line/arrow/marking analyser. GE07 is exported only as spatially grouped OBJ artwork, with runway designators separated from bounded gate/stencil groups; it cannot fall back to `.lin` or `.pol`. Add a GE_LINE/GE_NUM texture-name alias only for locating the source image, never for deciding the model category. See `PATCH-NOTES-0.7.91-VHHH-BGL-MARKING-ROUTING.md`.

# MSFS2XP 0.7.90

Fixed the compact generic runway-glyph regression: a filled 4.0 m × 1.5 m marking is preserved as OBJ artwork before the open-ribbon line fallback, while the wider-aspect apron-line fixture remains eligible for `.lin`. No other classification/export paths changed. See `PATCH-NOTES-0.7.90-COMPACT-RUNWAY-GLYPH-GUARD.md`.

Rebased on 0.7.79 and changed only GE06 line candidate recovery. Wider open ribbons and recoverable centreline paths are now eligible for `.lin`; compact multi-contour artwork remains an OBJ. Runway, arrow, pavement, Bezier and endpoint-merging production paths are unchanged. See `PATCH-NOTES-0.7.89-GE06-LINE-RECOVERY-ONLY.md`.

## 0.7.79

- Fix GE06 mixed-texture-group classification: a GE06 texture path selects only its own texture group in a generically named multi-group model; sibling asphalt/concrete groups remain on the ordinary pavement path.
- Keep GE06 models location-sensitive for cache keys even when GE06 identity is discovered only from one material's texture path. Separate cache-context detection from whole-library and per-group classification.
- Preserve the all-groups fallback only for an explicitly GE06-named library.

## 0.7.78

- Share ordinary projected-mesh cache entries across placements while retaining location-specific entries for GE06 after checking library, mesh, material, and texture identity.
- Restore one shared OBJ for repeated small records and sequential per-record tile numbering for large models.
- Update soft runway regression to verify fill/ring OBJ output rather than obsolete .pol output.

## 0.7.77 — revert projected-mesh cache change and preserve runway/gate artwork as OBJ

- Reverted the 0.7.76 placement-insensitive projected-mesh cache-key change; based on 0.7.75 to preserve earlier line handling.
- Detects textured runway marking decals by runway-footprint overlap and exports them as UV-preserving draped OBJ geometry rather than `.pol`.
- Arrow shaft/head association now works across separate glTF meshes in GE06 atlas groups.
- Added regression coverage for these cases.

## 0.7.75 — GE06 residual-object diagnostic scope fix

- Fixed E0425: the GE06 branch's local residual cluster list was referenced outside its scope in the summary diagnostic.
- Added a branch-independent residual object-group counter and populated it from the GE06 runway/artwork clusters or the non-GE06 residual clusters, as appropriate.
- No classifier thresholds, OBJ/.pol/.lin routing, geometry, Bezier fitting, or endpoint-joining behaviour changed.

## 0.7.73 — compile fix for GE06 arrowhead association

- Convert the `f32` physical component dimensions (`cap_major`, `cap_minor`, and `line_width`) to `f64` before comparing them with the `f64` projected endpoint/cross-track distances. This resolves the two E0308 errors in `component_has_nearby_arrowhead_fragment` without changing its thresholds or classification behaviour.
- Discard the unused source-name tuple member when resolving a projected-line texture, eliminating the accompanying unused-variable warning.
- No geometry thresholds, line styles, Bezier fitting, endpoint merging, or object/polygon routing are changed.

## 0.7.72 — keep GE06 arrows/runway artwork as OBJ and correct dashed-edge style

- Correct `PaintedLineKind::EdgeDashed`: it now maps to the ordinary broken-line apt.dat style (2), not the wide double-broken style (9).
- Select the GE06 line-only analyser from the actual selected texture group when the GE06 identifier survives only in the material base-colour path. The GE06 group is scoped independently, so unrelated pavement texture groups in the same model remain on the pavement path. Residual GE06 artwork therefore reaches the OBJ fallback instead of the mixed-atlas polygon path.
- Improve generic-name direction-arrow recognition using a more tolerant shaft/shoulder/tip width profile. Recognise separately triangulated arrowhead fragments and protect the adjacent shaft from `.lin` extraction.
- Extend runway-glyph protection with a PCA-envelope and projected-fill fallback for irregular/multi-contour glyph geometry whose boundary graph cannot produce the normal ribbon dimensions.
- Add regression tests for texture-group scoping, split arrowhead/shaft export, arrow profiles and dashed single-edge style.
- Leave Bezier fitting, endpoint joining, GE07 gate/stop grouping and unrelated pavement grouping unchanged.

## 0.7.71 — restore GE06 line eligibility while retaining glyph/arrow guards

- Narrow the arrow guard to require a genuine one-ended shaft/shoulder/tip profile; constant-width curved ribbons are no longer rejected because their PCA cross-sections broaden.
- Replace the overly broad >0.7 m / >0.9 m blanket glyph exclusion with a compact, broad, low-aspect-ratio boundary-derived decal test.
- Keep explicit arrow/runway-number naming hints and the GE06-only scope.
- Add regression coverage for wide elongated edge lines and constant-width curved ribbons.

## 0.7.70 — keep runway numbers and direction arrows as OBJ artwork

Fix the failed 0.7.69 name-only exclusion for VHHH_GE06: the actual glTF meshes often have generic names, so runway digits and arrows bypassed the name guard and were accepted by the geometry-first line classifier. Apply artwork-name checks to material names and base-colour texture identifiers as well. Add a connected-component geometry guard for one-ended arrowhead flares (narrow shaft expanding near one end) and for broad runway-number glyph components. Keep uniform-width taxi/apron ribbons eligible for `.lin` extraction. Scope all changes to the GE06 classifier; leave GE07 gate/stop grouping, object fallbacks, Bezier fitting, line joining and pavement routing unchanged. Add synthetic generic-name arrow, broad-glyph, and ordinary-line regression cases.

## 0.7.68 — Bezier span accounting and local seam snapping

Count only non-zero anchor-to-anchor transitions when enforcing the six-cubic Bezier fitting budget; the coincident records required by X-Plane/WED for open endpoints and split handles are control encoding, not additional curve spans. When joining adjacent line features across an export seam, snap only the downstream start-anchor records and their attached outgoing handles. Do not translate the entire downstream path: this prevents cumulative seam corrections from moving its far endpoint or altering the remainder of a multi-chunk path. Preserve the downstream handles and all subsequent anchors in their original geographic positions. Add regressions for closed and open curved ribbons using actual geometric-span counts and for three-piece chains whose final longitude and latitude must remain unchanged.

## 0.7.67 — Bezier coordinate order and WED split-node encoding

Keep DSF `.lin` point/control planes explicitly ordered as (longitude, latitude, control longitude, control latitude), using named geographic fields for controls. Correct the Bezier node convention: a normal node stores its outgoing handle, so the fitted C2 handle at a segment end is reflected through its endpoint before serialization. Encode asymmetric/broken nodes using X-Plane WED's native coincident-point sequence (reflected incoming handle, anchor, outgoing handle), allowing connected Bezier fragments to form one `.lin` feature without averaging or losing either handle. Merge compatible and split-handle endpoints into one DSF line command across export seams up to 20 cm, using a 5 mm tolerance only for collapsing near-identical handles; a mutual unique-endpoint check protects branches and ambiguous junctions, while near-reversals, mismatched styles, closed paths and unrelated geometry remain separate. Deduplicate generated atlas `.lin` resources by rendered crop pixels and serialized scale so components with identical appearance can share one definition index. For GE06 only, continue combining meshes inside the same resolved texture group across material splits. GE07 gate/stop classification and ordinary pavement/material boundaries are unchanged.

## 0.7.66 — split-handle-safe Bezier line export

Fit each cubic span with its own incoming and outgoing control points. Keep adjacent spans in one `.lin` chain only when the join can be represented by X-Plane's mirrored single-handle node. Where it cannot, split the geometry into two open line features sharing the exact same endpoint, so each side retains its independent handle. This avoids the previous averaging of incompatible handles while preserving continuous texture phase at ordinary smooth joins.

## 0.7.65 — dedicated VHHH_GE06 line extraction

Recognise VHHH_GE06 as a dedicated painted-line source, route all of its texture groups into a line-only analyser, and recover short dashes, edge strokes, double-edge strips and compact curves as custom `.lin` features. GE07's mixed gate/stop/pavement safeguards are left unchanged. Any GE06 geometry that cannot be converted safely is preserved as OBJ artwork rather than dropped or exported as `.pol`.

## 0.7.64 — recover omitted MSFS taxi-path marking types

Export previously skipped centreline and edge markings from additional MSFS taxi-path types and recover parking lead-in paths.

## 0.7.69
- Keep runway-number/designator artwork and directional arrows in GE06 as OBJ objects rather than converting their strokes into custom lines.
- Leave all other line extraction, Bezier, connectivity, GE07 gate/stop, and pavement logic unchanged.

## 0.7.74 — runway and gate artwork objects

- Route every GE06 marking component touching a runway footprint to draped OBJ geometry, using actual component vertices rather than centroid-only checks.
- Route long gate lead-in marking components to OBJ when their geometry reaches the gate stand area, including separate arrowhead/shaft components.
- Export flat-colour runway paint decals as draped OBJ geometry; do not silently fall back to `.pol` if triangulation fails.
- Use `earcutr` for concave runway-marking contours and skip a failed optional feather ring without losing the base object.
- Correct the generated runway decal source-axis signs to compensate for OBJ8's X/Z coordinate negation.
- Preserve Bezier fitting, DSF line joining, GE07 gate grouping, stop-position objects and the ordinary pavement path.

## 0.7.120

- Derive non-zero pavement texture headings from explicit MSFS rotation or elongated apron/taxiway geometry.
- Join same-texture line segments across translated along-stroke UV ranges while retaining cross-stroke band, material, texture and animation-part safeguards. Preserve a canonical source UV crop and existing Bezier centreline.


## 0.7.140 — measured GE06 Bezier fallback

- Replace the 61-node polyline fallback with a bounded measured cubic spline for compound GE06 curves.
- Stabilise fitted handles and local tangent estimates to prevent bay lead-in Bezier overshoot.
- Scale physical fit tolerances into source mesh units before curve fitting.

## 0.7.141 — curved endpoint placement safeguards

- Compared the current curve path with the earlier endpoint, Bezier-coordinate, and seam-merge fixes. The 0.7.140 work changes control handles but preserves the measured first and last anchors.
- Restricted PCA-plane end-cap extrapolation to locally straight endpoints whose tangent is closely aligned with the component principal axis. This prevents a curved terminal tangent from intersecting a global PCA plane at a laterally displaced point.
- Strengthened open-boundary cap pairing: both paired sides must travel consistently at both ends, and candidate end-cap edges must be directionally compatible. This rejects false cap pairs caused by short triangulation edges at bends.
- Preserved the named longitude/latitude conversion and the local DSF seam-snap implementation from the earlier Bezier coordinate and chain-merge fixes.
- Added regression coverage for skipping PCA extrapolation at curved or off-axis endpoints while retaining straight axis-aligned end-cap recovery.

---

## Consolidated historical patch and release details

The records below were previously distributed as separate patch-note and release-note files. They are retained here so this file is the single cumulative history for the project. New versions should add their complete notes to the top of this file; do not create separate per-version note files.

### 0.7.27 — MSFS2XP 0.7.27 — taxi-path flag coverage fix (patch note)

#### Fixed

The 0.7.26 test suite's remaining failure, `convert::lines::tests::path_flags_are_used_only_without_painted_lines`, exposed a gap in path-flag suppression. The coverage index only considered lines that carried lights. An unlit MSFS painted centreline coincident with an airport taxi path therefore failed to suppress the path's centreline light flag, leaving an unwanted light code on the same geometry.

The converter now builds a separate geometric coverage index for unlit painted centre/edge markings. A taxi-path flag is suppressed only when that unlit marking covers the corresponding centreline or edge. The index is separate from the lit-feature index, so it does not report unlit markings as already-lit and does not suppress unrelated path flags elsewhere in the airport. Painted styles that are not centre/edge lines are excluded from this coverage check.

A regression test also verifies that an unlit painted marking away from a taxi path does not suppress that path's light flag.

#### Validation

The failing test's input geometry and intended output are covered by the new logic and existing regression assertion. This environment does not have `cargo`/`rustc`, so the Rust test suite could not be executed here. Run the normal Apple Silicon build script; it invokes `cargo test` before building the app.

### 0.7.28 — MSFS2XP 0.7.28 — ground-marking component instancing build (patch note)

This build starts from the original **0.7.28 source archive**. It does not import the projected-mesh/object rewrites, tiling changes or texture-heading edits from 0.7.29–0.7.37. The apron geometry, line handling, material resolution, texture conversion, native jetway code and existing 0.7.28 behaviour remain the baseline.

#### Targeted change

Some MSFS projected-ground models contain several small marking islands spread across a large airport area. Treating the entire model as one near-planar DSF polygon set can create an unwieldy global marking. This build detects those unusual cases and emits separate, locally centred draped OBJ8 objects for the distant disconnected marking clusters.

- Triangles are connected by shared projected X/Z edges, not merely by their original vertex indices. This recognises a continuous surface even when the GLB duplicates vertices at UV seams.
- Components whose bounding boxes are within 80 m are grouped together, retaining multi-piece letters, arrows and other nearby marking fragments as one local cluster.
- The object split is activated only when at least two clusters remain and the separation between clusters is at least 200 m. Ordinary compact ground meshes continue through the unchanged 0.7.28 DSF polygon path.
- Each emitted object is re-centred at its local cluster origin. Its OBJ8 vertices retain the source triangles, normals, winding and original UVs.
- The DSF object placement is offset from the parent projected-mesh origin using the original model scale, isotropic earth correction and source heading. The placement keeps the parent heading, so the object-local geometry lands where the original MSFS vertices did.
- Identical centred marking geometry, material/texture, alpha class, layer and scale reuses one OBJ8 definition. Every use gets its own correctly offset placement. The cache is shared across projected-mesh GUIDs for this conversion run, not just within one model.

#### Regression coverage added

- Two identical 4 m markings 500 m apart are detected as two spatial clusters.
- Nearby disconnected fragments remain on the ordinary 0.7.28 polygon path.
- The two distant identical markings produce the same centred object cache key, proving the object definition can be reused.
- A 90-degree parent heading and non-unit scale produce the expected geographic offset for a split component placement.

#### Validation notes

The source, build script and ZIP can be inspected on macOS. This environment has no Rust toolchain (`cargo`, `rustc` or `rustfmt`), so the Rust tests and Apple Silicon compilation could not be executed here. The included build script runs the full Cargo test suite before producing the app. A successful Mac build and an X-Plane test of at least one airport with a widely spread projected marking are still required.

#### Deliberately unchanged

This build does not change all near-planar ground markings into objects. Only far-separated disconnected clusters are promoted. It does not add SAM/openSAM output, does not rework `.lin` generation, and does not change the 0.7.28 apron texture-heading logic.

### 0.7.28 — MSFS2XP 0.7.28 — test regression hotfix (patch note)

This hotfix remains on the 0.7.28 ground-marking component-instancing branch. It does not import the 0.7.33–0.7.37 projected-mesh rewrites or the 0.7.32 texture-heading branch.

#### Fixes

- **Material-less MSFS aprons:** UV scale, rotation and draw priority continue to be read from the record, but opacity/falloff are only interpreted when a non-nil material GUID is present. A nil material record therefore remains opaque with no falloff, as the regression test expects.
- **MSFS apron coordinate tests:** boundary vertex matching and contour-bound checks now account for the 32-bit fixed-point latitude/longitude quantization used by BGL records. The previous `1e-8` degree tolerance was tighter than one representable coordinate step and rejected the same correctly decoded source vertices.
- **Split decal tiling test:** the parent-frame test now measures displacement in the two-dimensional UV vector. With a rotated texture the displacement can be predominantly in T, so checking S alone incorrectly reported that the frame had not moved the pattern.

#### Preserved

- 0.7.28 ground-marking component grouping and instancing change.
- Original 0.7.28 apron and decal production geometry, heading and UV mapping, except the material-less opacity/falloff guard above.
- Existing native jetway and build configuration.

#### Validation

The source changes were inspected, the test coordinate tolerances were checked against the BGL fixed-point codec resolution, the build script passed `bash -n`, and the archive passed `unzip -t`. Rust tests and compilation were not run in this environment because `cargo` and `rustc` are unavailable; run `cargo test` from the project directory on macOS before building the executable.

### 0.7.28 — MSFS2XP 0.7.28 — apron geometry, texture heading and custom painted lines (patch note)

#### Apron polygon geometry

MSFS apron records contain an explicit vertex count, triangle count, vertex array and triangle-index array. Earlier conversion scanned the record for the longest run of plausible geographic coordinates and assumed that run was already a perimeter. On triangulated records that could keep an internal diagonal or use a vertex order that crossed the apron itself.

0.7.28 reads the known arrays directly for both MSFS layouts (`0xD3` and `0xD0`). It counts undirected edges across the triangles: an edge used twice is internal, and an edge used once belongs to a surface boundary. The boundary edges are walked into closed loops, and the largest exterior loop is supplied as the apron outline. When the explicit topology is absent or malformed, the code conservatively retains the explicit vertex order or uses the legacy scanner as a last resort.

The current `RawApron` model stores one outer ring, so inner holes/multiple separate islands are not yet represented as independent windings. A degree-four articulation where two contours touch at one vertex is split into its two simple loops before choosing the largest outer contour. This handles the one such topology found in the supplied VHHH 2024 airport BGL; it does not yet provide general multi-winding/hole support.

#### Texture heading

The MSFS BGL apron `heading`/`MaterialRotation` property is in radians. The UV basis now maps positive heading clockwise from north: the texture's up vector follows the recorded heading and its right vector is 90 degrees clockwise from it. The tiling, stretching and repeat-size rules remain separate; this change does not replace source textures with X-Plane stock artwork.

Apron tiling, rotation, priority, opacity and falloff are now read for MSFS records even when the material GUID is nil. That avoids discarding the placement fields merely because the source material reference is missing.

#### Painted lines

Valid MSFS painted-line records are emitted using package-local X-Plane `.lin` resources and DSF line primitives, not filled `.pol` resources. Source MSFS line textures are retained when they can be resolved and decoded; a generated line texture is used only when the source image is unavailable or unusable. For lines that carry lights, the apt.dat row is retained as a line-code-zero light carrier while the painted surface itself is drawn by the custom `.lin` resource.

The `--no-lines` option now disables both custom line generation and the apt.dat suppression switch, preventing markings from being removed when the custom line resource is also disabled.

#### Validation

Added regression coverage for shuffled vertex order, internal triangle diagonals, two contours touching at one vertex, the distinct `0xD3` and `0xD0` array offsets, heading rotation, nil material GUID handling, trailing painted-line payload and custom-line resources without filled polygon resources. The GUI title test now derives its expected version from Cargo metadata. The DSF writer already has round-trip tests proving `.lin` resources use two-coordinate line pools and open/closed line parameters.

This environment does not contain `cargo` or `rustc`, so I could not execute the Rust test suite or compile the macOS binary here. Run `Build for Apple Silicon.command` on the Mac; it runs `cargo test` before building the executable. The screenshots' airport should then be converted again and checked in X-Plane/WED; this package has not been runtime-tested in X-Plane.

Native jetway fixes from 0.7.27 are retained. SAM/openSAM output is intentionally not part of this release.

### 0.7.30 — MSFS2XP 0.7.31 — prevent projected-ground polygons from disappearing (patch note)

#### Root cause in 0.7.29

The new contour builder treated any non-manifold edge, UV-discontinuous shared vertex, or ambiguous/open boundary as a fatal error for the whole projected-mesh placement. The caller propagated that error with `?` and skipped the placement, so one problematic mesh component could remove every polygon for that projected mesh. In addition, the edge key included UV coordinates; duplicated vertices at a normal GLTF UV seam therefore failed to identify a shared geometric edge.

#### Correction

- Internal edges are identified by projected X/Z geometry only. UV coordinates no longer participate in geometric edge identity.
- UV continuity is checked separately. A component with a UV discontinuity is preserved as its original textured triangles because one single DSF polygon cannot represent a discontinuous UV chart without changing the texture mapping.
- Non-manifold edges, duplicate/overlapping faces, ambiguous boundary vertices and open contours no longer abort the complete placement. Only the affected connected component falls back to its source triangles; valid components in the same model still merge into boundary polygons, including four-corner quads.
- Exact duplicate faces with identical position and UV triples are deduplicated before edge accounting.
- Contours above the DSF command’s 65,535-vertex range fall back to source triangles for that component; the DSF serializer otherwise silently skips a single polygon too large for its 16-bit range.
- A warning is logged for every component that uses triangle fallback, identifying UV discontinuity, non-manifold topology, or an oversized boundary.
- Regression tests cover UV-seamed shared edges and a mixed model containing one valid quad component plus one non-manifold component. The expected result is visible geometry in both cases, with only the problematic component falling back.

#### Preserved baseline

This release continues from the 0.7.28 ground-marking component-instancing branch. It does not import the 0.7.33–0.7.37 experimental projected-mesh path. Apron/decal conversion, texture/material resolution, native jetways, custom painted-line conversion and far-separated marking instancing remain otherwise unchanged.

#### Validation status

The source and build kit are packaged with regression tests. The current environment does not provide `cargo`, `rustc` or `rustfmt`, so Rust compilation and the test suite have not been run here. On Apple Silicon, `Build for Apple Silicon.command` runs `cargo test` before building the executable. Verify the generated airport scenery in X-Plane, especially the projected-mesh markings that were missing in 0.7.29.

### 0.7.31 — MSFS2XP 0.7.31 — retain all projected marking contours (patch note)

#### Baseline

This release continues from the 0.7.28-based projected-polygon visibility branch in 0.7.31. It does not import the 0.7.33–0.7.37 experimental geometry rewrites.

#### Fix

The contour builder previously selected only the largest boundary loop from each edge-connected triangle component. That loses smaller nested or overlay contours in projected-ground markings, including parts of stencils and glyph artwork. The writer now emits every valid closed loop for the component, ordered largest-first. Each loop retains its original geographic coordinates and UVs and references the same material/polygon definition. Separate connected components remain separate polygons.

A component with a DSF 16-bit polygon-range overflow still falls back to its source triangles. UV-seamed or non-manifold components retain the existing safe fallback.

#### Heading investigation

The current placement transform is preserved because the user reports that placement positions are now correct. This release does not globally rotate UVs or geometry by 90 degrees: doing so would fix some meshes while breaking correctly oriented ones. The remaining 90-degree cases need identification by projected-mesh/model name and a screenshot or source mesh sample. The current writer uses the mesh's baked GLB node transforms, MSFS X/Z axis mapping, and the placement's clockwise heading exactly once.

#### Validation

The source was statically checked and the build script/version metadata updated. Rust compilation and `cargo test` were not run in this environment because Cargo/rustc are unavailable. Run `Build for Apple Silicon.command` on an Apple Silicon Mac.

### 0.7.32 — MSFS2XP 0.7.32 — markings as objects, pavement as polygons (patch note)

This build continues from the 0.7.28-based source branch carried forward in 0.7.31. It does not import the later 0.7.33–0.7.37 experimental projected-mesh rewrites.

#### Ground-marking handling

- Projected meshes identified as markings are sent through the ordinary draped OBJ8 conversion path instead of the DSF polygon contour path.
- Explicit marker names in the library model, mesh, material or base-colour texture take precedence. Signals include marking/decal, lettering, number, arrow, stencil, gate/stand, paint, symbol and hatch terminology.
- When names are inconclusive, compact flat meshes are treated as artwork and remain objects. The existing far-separated marking-cluster path still recentres and reuses distant repeated marking islands.
- Object conversion retains the source geometry, normals, texture coordinates, material texture and projected-mesh placement heading.

#### Pavement handling

- Pavement-like projected meshes remain draped DSF polygons. Explicit asphalt, concrete, apron, runway, taxiway, pavement, brick, paver and similar names identify the surface family. If names are uninformative, a broad, large footprint is treated as pavement; long narrow unlabelled strips remain marking-like.
- Triangle topology is used only to discover each pavement surface's exterior boundary. Shared internal diagonals are cancelled, allowing two source triangles forming a rectangle to become one four-corner polygon.
- UV discontinuities do not trigger triangle output. The polygon boundary is kept whole and one source UV per spatial boundary vertex is selected. This can simplify a true UV chart discontinuity at a shared vertex; it avoids splitting one pavement slab into triangle polygons.
- If a component is non-manifold, open, ambiguous or exceeds the DSF polygon vertex limit, it is logged and omitted. It is not converted into per-source-triangle polygons. This is intentionally preferable to a triangle soup, but may leave a malformed source component absent and should be checked in the simulator.

#### Validation

- Added regression tests for marking/pavement classification, UV-seamed quad reconstruction and the no-triangle fallback rule.
- ZIP contents and the Apple Silicon builder script can be inspected on macOS. This environment has no `cargo`, `rustc` or `rustfmt`, so Rust compilation and the test suite were not run here. The included Mac build script runs `cargo test` before producing the app; do not treat this archive as a verified successful build until that completes.

### 0.7.38 — MSFS2XP 0.7.38 — UV-safe pavement polygons and separate marking quads (patch note)

#### What changed

#### Pavements

- Pavements still use DSF draped polygons, not OBJ triangles.
- Triangle adjacency now includes the full UV values at both endpoints of a shared edge. Geometric position alone is no longer sufficient to connect faces.
- This prevents the previous failure where a UV seam was collapsed and one arbitrary UV was copied to the whole polygon boundary.
- Shared internal edges are removed only inside a UV-continuous component. Output must be a closed contour with at least four vertices.
- There is no source-triangle fallback for pavement. A component with a UV seam that cannot form a safe four-corner-or-larger contour is logged and omitted rather than rendered with incorrect texture coordinates or triangulated.

#### Markings and letters

- Flat projected markings now use DSF polygons rather than the old OBJ fallback for near-planar meshes. Explicit marking words are read from library, mesh, material and texture names, but an asphalt-named material by itself no longer classifies a compact letter quad as pavement.
- Markings are deliberately not merged by connected-component boundaries.
- Only consecutive source triangles are considered as a pair. A pair is merged only if it shares the same position+UV endpoints, lies on opposite sides of its shared diagonal, forms a convex rectangle-like quad, has approximately right angles and parallel/equal opposite edges, and its four UV corners form an affine parallelogram.
- Each accepted pair becomes one separate four-corner polygon. Adjacent letters are not joined, even if they touch geometrically or share a continuous UV edge.
- A triangle that cannot be safely paired remains its own three-corner marking polygon, preserving the original per-vertex texture coordinates.

#### Validation

Added regression coverage for:

- A two-triangle marking quad preserving each original UV corner.
- Two adjacent/touching letter quads producing two polygons rather than one merged polygon.
- A pavement UV seam not being collapsed into a polygon with corrupted UVs.
- Pavement quads remaining four-corner polygons and malformed pavement components not falling back to triangle polygons.

The ZIP archive can be checked independently. This environment does not have `cargo`, `rustc` or `rustfmt`, so Rust compilation and test execution were not possible here. Run the included Apple Silicon builder on macOS; it executes `cargo test` before compiling the release binary. The new rules should then be validated against the VHHH scenery in X-Plane, especially UV-seamed pavement surfaces.

### 0.7.39 — MSFS2XP 0.7.39 — adjacent-letter UV test assertion correction (patch note)

#### Cause of the reported failure

The failing test fixture gives the second letter S coordinates of 0.20..0.40, but the test asserted that this polygon had S coordinates at or above 0.60. The assertion was inconsistent with the test input. The user's run showed 1,564 tests passing and only this assertion failing.

#### Correction

- Preserved the original fixture geometry and UVs, including the shared 0.20 UV edge between the two touching letters.
- Corrected the second-letter assertion to check its actual supplied 0.20..0.40 S-coordinate range.
- Kept the assertion that the output consists of exactly two four-corner polygons, one per letter.
- No production polygon-generation logic was changed in this patch. Pairing rules, pavement UV-continuity rules, and the no-letter-merging behaviour remain as in 0.7.38.

#### Validation

The user's reported run showed 1,564 tests passing and only this assertion failing. This environment has no Cargo/Rust toolchain, so the corrected Rust test could not be rerun here. The archive is checked for ZIP integrity and the builder script for shell syntax. Run `cargo test` on the Apple Silicon Mac to confirm.

### 0.7.40 — MSFS2XP 0.7.40 — material UV rotation correction (patch note)

#### Cause

The GLB reader already applied `UVTilingU/V` and `UVOffsetU/V` from
`ASOBO_material_UV_options`, but silently ignored the extension's
`UVRotation` value. Models that relied on the material transform therefore
lost their authored texture rotation. The projected-ground marking code was
preserving the UVs it received; the rotation was missing before those
polygons were produced.

#### Correction

- Read `UVRotation` as a radians value, defaulting to zero.
- Apply the material transform in scale → rotation → offset order, using the
  glTF UV-origin rotation convention.
- Apply it once during GLB vertex loading, before the geometry is routed to
  either projected DSF polygons or the normal OBJ mesh path. This keeps the
  geometry, triangle pairing and letter boundaries unchanged.
- Keep old output identical when the source has no rotation or specifies zero.

#### Regression coverage

A GLB fixture with UV `[0.25, 0.75]`, non-uniform tiling `[2, 4]`, a 90-degree
rotation and offset `[1, -2]` must produce `[4, -2.5]`. The test also checks
that the parsed material retains the rotation value. The pre-existing tiling
test continues to cover the zero-rotation path.

#### Validation limitation

This environment does not have `cargo`, `rustc` or `rustfmt`, so the Rust test
suite and native macOS build could not be executed here. The source patch,
fixture math, shell syntax and archive integrity should be checked before use;
run `cargo test` with the included Apple Silicon builder on the target Mac.

### 0.7.41 — MSFS2XP 0.7.41 — UV rotation and texture-coordinate follow-up (patch note)

#### Further causes found in 0.7.40

A source review found three omissions that can produce markings with the wrong
orientation or atlas chart:

1. The 0.7.40 material `UVRotation` matrix used the inverse of the positive
   glTF UV-space matrix. Version 0.7.41 now uses the positive glTF convention.
   Microsoft's public SDK page lists `UVRotation` but does not publish its
   exact matrix or pivot, so the Asobo-field sign still needs comparison against
   a real MSFS model/simulator result; the standard `KHR_texture_transform`
   convention itself is specified by Khronos.
2. The GLB reader always loaded `TEXCOORD_0`, even when a base-colour
   `TextureInfo` selected another set with `texCoord`.
3. The reader did not apply `KHR_texture_transform` on the base-colour
   `TextureInfo`, including that extension's optional `texCoord` override.

#### Changes

- Use the specified positive-angle glTF UV-space matrix for
  `KHR_texture_transform`; use the same matrix as the working interpretation
  for MSFS material-wide `UVRotation`, pending validation against a real MSFS
  asset because Microsoft does not document that matrix or its pivot publicly.
- Honour base-colour `TextureInfo.texCoord`; an extension-level `texCoord`
  override takes precedence.
- Apply KHR scale, rotation and offset first, then apply the MSFS material-wide
  tiling, rotation and offset.
- If the requested UV set is absent, issue a warning and fall back to
  `TEXCOORD_0` rather than silently reading the wrong attribute.
- Preserve the existing per-vertex UV association and projected-polygon
  triangulation/quad-pairing logic.

#### Regression fixtures

- Positive 90-degree MSFS `UVRotation` after non-uniform tiling and before
  offset.
- A base-colour texture selecting `TEXCOORD_1`.
- A base-colour KHR transform overriding `texCoord` back to `TEXCOORD_0`,
  then applying scale, positive 90-degree rotation and offset.

#### Validation notes

The GLB fixture structure and expected affine-transform results were inspected
in this environment. A Rust compiler/Cargo toolchain is not installed here, so
`cargo test` and the Apple Silicon application build could not be executed.
The included Apple Silicon build script should run the full test suite before
building the app. The diagnostic `uvcheck` example reports each material's
effective base-colour UV set and transform extensions; run it against the
source package to identify models/materials that use non-default UV channels.
A real scenery BGL/GLB sample is still needed to identify which features are
present in the remaining misoriented polygons and to verify the Asobo rotation
sign/pivot against MSFS.

#### Superseded by 0.7.42

The 0.7.41 rotation-matrix direction described above was incorrect for
`KHR_texture_transform`. Version 0.7.42 restores the Khronos matrix and updates
the regression tests. The UV-set selection and per-texture transform handling
introduced in 0.7.41 remain in place.

### 0.7.42 — MSFS2XP 0.7.42 — UV rotation direction regression fix (patch note)

#### Confirmed regression in 0.7.41

The 0.7.41 change reversed the rotation matrix in `transform_uv`. Its matrix
was not the Khronos `KHR_texture_transform` matrix. In glTF, UV origin is at
the upper-left, and the extension's specified matrix is:

- `u' = cos(r) * u + sin(r) * v + offsetU`
- `v' = -sin(r) * u + cos(r) * v + offsetV`

The 0.7.41 formula instead used `u' = cos(r)u - sin(r)v` and
`v' = sin(r)u + cos(r)v`, reversing quarter-turn orientation. 0.7.40 used
the Khronos matrix; 0.7.41 accidentally changed it.

#### Fix

- Restore the Khronos matrix in the shared UV transform helper.
- Apply transforms in scale -> rotation -> offset order.
- Update the direct mathematical regression test and the GLB fixture tests.
- Leave UV-set selection, polygon triangulation, triangle pairing and polygon
  geometry unchanged.

The same matrix remains the working interpretation for MSFS
`ASOBO_material_UV_options.UVRotation`. Microsoft's public schema documents
the field and gives radian-valued examples, but does not state its matrix
orientation or pivot. That convention therefore still needs validation with
a source MSFS asset/simulator comparison.

#### Validation limits

This environment does not have `cargo` or `rustc`, so the Rust test suite and
Apple Silicon build could not be executed here. The test expectations were
checked independently against the Khronos matrix; the build script syntax and
archive integrity are checked separately. A source airport BGL/GLB is still
needed to determine whether any remaining misrotated polygons use a different
path (for example, BGL apron/decal records rather than GLB projected meshes).

### 0.7.43 — MSFS2XP 0.7.43 — VHHH GE_NUM ground-marking classification (patch note)

#### What the provided asset identifies

The repository contains `VHHH_GE_NUM.PNG.DDS`, a 4096 × 4096 DXT5/BC3 atlas with 13 mip levels. The asset name uses the abbreviated `GE_NUM` identifier rather than the full word `number`. The model identifiers reported for this scenery use the matching `VHHH_GE07` / `vhhh_GE_num` naming.

#### Bug corrected

The projected-mesh classifier previously recognised `number`, `gatenum`, and `standnum`, but not the airport-library abbreviation `GE_num`. Its marking-name check therefore missed this family. A large, near-planar atlas mesh could then fall through to the footprint heuristic and be treated as pavement. Pavement meshes use connected-contour reconstruction; marking meshes use separate source-face polygon handling. That is an unsafe classification for an atlas made of individually mapped ground markings.

The classifier now recognises both `ge_num` and the compact `genum` spelling in library, mesh, material, and texture identifiers. The MaterialLib ground-material classifier recognises the same abbreviation as a decal. Source UV values are preserved; no generic quarter-turn is applied.

#### Regression coverage

- A large mesh named `vhhh_GE_num` under library name `VHHH_GE07` must be classified as artwork, not pavement.
- A generic large mesh using `VHHH_GE_NUM.PNG.DDS` must also be classified as artwork based on its atlas identifier.
- A MaterialLib material named `VHHH_GE_num` must be treated as a decal.

#### Validation limits

The DDS header was read directly from the repository and its dimensions, format, mip count, and exact filename were verified. The ZIP archive, version metadata, and Apple Silicon build-script shell syntax were checked. This environment does not have `cargo` or `rustc`, so Rust compilation and the test suite could not be run here. The output still needs to be tested with the affected scenery in X-Plane. This is a targeted classification correction, not proof that every remaining quarter-turn case in other models has been resolved.

### 0.7.44 — MSFS2XP 0.7.44 — grouped gate markings and light-preserving custom lines (patch note)

#### Gate numbers and stop-line artwork

Named projected gate-number models (including the VHHH `GE_num` / `GE_NUM` family) and gate stop-line models are no longer routed through the generic flat-marking polygon export when they can be safely grouped. The converter discovers connected triangle islands, joins nearby islands by a bounded spatial gap, centres the complete marking group in its source mesh frame, and writes a draped OBJ8 object. It emits a separate object placement for each spatially separate marking in the source mesh, so a label such as `N24R` is kept together rather than split into one independently placed object per glyph.

The object is built from the original source triangles. Vertex positions are shifted only by the group's local X/Z centre; normals, winding and original UV coordinates are preserved. No generic 90-degree UV correction is applied. The grouping heuristic uses a 2.6 m component gap for gate numbers and 6.0 m for gate-stop markings. Those values are deliberately local grouping tolerances, not a universal airport-wide merge distance; unusual source layouts may require adjustment.

Texture/alpha groups are emitted separately where the source model requires separate OBJ8 texture resources, but all such resources for one spatial marking share the same placement centre. A source marking using one texture group is one OBJ8 object.

#### Painted lines and lighting

Ordinary MSFS painted-line records are exported as custom package-local X-Plane `.lin` resources, not filled `.pol` resources. The `.lin` texture coordinates use S across the line and T along its length; the converter writes explicit left/centre/right S offsets and does not add `MIRROR`, which could reverse directional artwork around bends.

X-Plane's `.lin` format has no night-light channel. For a source painted-line row with lights, the converter therefore draws the paint through the custom `.lin` resource and retains the corresponding apt.dat row with its line style set to 0. This preserves the light nodes while preventing duplicate painted geometry. Lines without lights have their redundant apt.dat paint rows removed after the `.lin` resource is emitted.

#### Regression coverage and validation

Added tests for `GE_num`, `GE_stop_line`, and descriptive gate-stop names; nearby glyphs grouped together while distant labels remain separate; source UV values preserved in the emitted OBJ8; draped layer assignment; custom `.lin` S/T parameters; no `MIRROR`; and a lit source painted line retaining its apt.dat light row as line code 0.

The source/build kit was checked for version consistency, shell-script syntax, archive integrity, and source-level regression assertions. Rust compilation and the simulator render test were not run in this environment because the Rust toolchain and X-Plane runtime are unavailable here. The grouping distances and the final appearance of a specific airport must therefore be confirmed with a local build and VHHH conversion.

### 0.7.45 — MSFS2XP 0.7.45 — grouped marking compile fix (patch note)

The 0.7.44 grouped-marking path called `write_grouped_gate_marking_objects` with `report` by value, but the helper takes `&mut ObjectsReport`. Since the enclosing `build` function owns a mutable `report`, the call now passes `&mut report`.

This is a narrow compile fix. It does not change gate-group clustering, object geometry, UV coordinates, stop-line grouping, custom `.lin` generation, or painted-line lighting retention.

Validation: source call-site/signature consistency, version metadata consistency, and build-script shell syntax were checked. A Rust toolchain is not available in this environment, so `cargo check`/`cargo test` and the Apple Silicon build could not be run here.

### 0.7.46 — MSFS2XP 0.7.46 — grouped marking UV test correction (patch note)

The 0.7.45 test `grouped_gate_markings_write_one_uv_preserving_obj_per_spatial_group` looked for raw GLB UV text (`0.1000 0.2000`) in an OBJ8 file. That expectation was incorrect: the common OBJ8 writer intentionally converts GLB V coordinates once (`t_obj8 = 1 - t_glb`) in `vertex_row`, while preserving S. The actual emitted values (`0.10000 0.80000`, etc.) are consistent with this established convention.

The test now parses OBJ8 `VT` rows and checks all four expected corners after the single V conversion. It still fails if S changes, if V is not flipped, if V is flipped twice, or if a 90-degree rotation/reordering changes the expected UV chart. Production grouping and vertex data-copy code are unchanged.

Validation in this environment: source-level consistency, build-script shell syntax and ZIP integrity. Rust tests could not be run because `rustc` and `cargo` are not installed here. Run `cargo test grouped_gate_markings_write_one_uv_preserving_obj_per_spatial_group` followed by `cargo test` on the Mac.

### 0.7.47 — MSFS2XP 0.7.47 — grouped marking placement and stop-line routing (patch note)

#### Gate-number placement

The previous implementation centred each gate group but derived its new
latitude/longitude through a second, approximate geographic transform. That
could separate the glyph from the yellow projected overlay.

The grouped OBJ is now centred on the exact X/Z bounds of its own connected
marking group. Its DSF placement is calculated from that same centre with the
same `MeshFrame::east_north`, heading rotation and `MeshFrame::latlon_of` used
by the projected-mesh polygon path. This avoids a second projection or an
unrelated geographic plane. Each label (for example, N24R) remains one OBJ8
object, with original per-vertex UVs, normals, winding and texture grouping.

Grouped gate numbers and stop bars are drawn at `markings 2`, above the
projected-mesh layer ladder and the yellow base overlay. The object vertices
are recentered only by the same group centre that determines the DSF placement.

#### Gate stop-line routing

The classifier now treats generic `StopLine`, `StopBar`, `HoldShort`, `HoldLine`
and `StopMark` identifiers as gate-stop artwork even without an explicit `Gate`
or `Stand` prefix. Such models are written as grouped draped OBJ8 objects and
no longer fall through to the generic projected-mesh `.pol` exporter solely
because their names are abbreviated.

#### Painted lines and the DSF format

Airport MSFS `PaintedLine` records continue to produce package-local
`objects/lines/*.lin` resources. The source S direction is mapped across the
line; texture T repeats along the path. If the source line carries lighting,
its apt.dat row is retained as a light-only record while the `.lin` draws the
paint. The `.lin` format itself has no night-light channel.

An important format detail: X-Plane's DSF command stream uses the command name
`polygon range` for both filled `.pol` features and `.lin` painted-line
features. A `.lin` feature is distinguished by its `.lin` definition and its
separate two-plane longitude/latitude pool (instead of the four-plane
longitude/latitude/S/T pool used by `.pol`). The X-Plane `.lin` specification
explicitly describes painted lines as polygons in DSF storage; that does not
mean they are exported as filled `.pol` art assets.

This release does **not** claim to turn every thin textured ribbon embedded in
a projected 3D mesh into a `.lin`. Those mesh ribbons are still `.pol` features
unless they are supplied as MSFS `PaintedLine` records. Automatically converting
an arbitrary ribbon requires reconstructing a centreline and cropping/re-
orienting the exact atlas UV region into a repeatable line texture; doing this
without that UV extraction would discard or rotate the source artwork.

#### Validation

Added/updated tests for source-origin placement, the elevated marking layer,
generic stop-line classification, and existing `.lin` DSF encoding. Static
source checks, shell syntax and ZIP integrity were checked in this environment.
The Rust test suite and Apple Silicon build were not run because Rust is not
installed here. On the Mac, run:

```bash
cargo test grouped_gate_markings_write_one_uv_preserving_obj_per_spatial_group
cargo test grouped_marking_instances_follow_the_exact_mesh_frame_centre
cargo test gate_marking_classifier_recognises_vhhh_ge_num_and_named_stop_lines
cargo test
```

### 0.7.48 — MSFS2XP 0.7.48 — GE_LINE texture-based stop-position classification (patch note)

#### Problem

The VHHH aircraft stop-position and related ground-line mesh uses the material
texture `VHHH_GE_LINE.dds`. Its mesh/material names do not necessarily contain
"stop", "hold", or "bar", so the 0.7.47 classifier could send the geometry
through the generic projected-mesh polygon path.

#### Change

The grouped gate-marking classifier now recognises the `GE_LINE` texture family
from the material base-colour texture name. Recognition is independent of mesh
name and accepts package-prefixed paths and compound image suffixes, including
`VHHH_GE_LINE.PNG.DDS`, `VHHH_GE_LINE.dds`, and compact `VHHH_GELINE.dds`
variants. These meshes are classified as `GateStopLine` and routed through the
existing spatially grouped draped OBJ8 writer, preserving per-vertex UVs and
placing each connected stop-position marking as a single object group.

This rule is intentionally specific to the `GE_LINE` family; it does not treat
every texture with the generic word `LINE` as a stop-position marking. Other
projected mesh ribbons still require separate centreline extraction before they
can safely become `.lin` resources.

#### Regression coverage

Added tests in which a generic mesh and generic material name are paired with
`textures/VHHH_GE_LINE.PNG.DDS` or `VHHH_GELINE.dds`. Both must classify as
`GateStopLine` even though no identifier contains the word "stop".

#### Validation

Static source, metadata, shell syntax and ZIP integrity checks were performed.
The Rust test suite and Apple Silicon build were not run in this environment
because Cargo/rustc are unavailable. Run on macOS:

```bash
cargo test gate_marking_classifier_recognises_vhhh_ge_num_and_named_stop_lines
cargo test
```

### 0.7.49 — MSFS2XP 0.7.49 — GE_LINE shared-atlas classification correction (patch note)

#### Why 0.7.48 was wrong

`VHHH_GE_LINE.dds` is a shared airport-wide line atlas. It textures both the aircraft stop-position markings and ordinary taxiway/apron linework. Treating the presence of this texture as a stop-line identifier promoted the entire textured mesh into the grouped gate-stop object path. This moved unrelated airport lines together and gave them an incorrect placement.

#### Change

- Removed the GE_LINE filename as a whole-mesh `GateStopLine` classification signal.
- Generic meshes using `VHHH_GE_LINE.dds` or a compact `GELINE` alias now remain on the ordinary projected marking path instead of being recentered as a single stop-position object.
- Explicitly named stop/hold/aircraft-stop-position geometry can still use the grouped stop-marking object path, including when its material uses GE_LINE.
- Kept GE_LINE recognised as marking artwork in the pavement-vs-marking classifier, so it is not reclassified as pavement merely because the material name is generic.

#### What remains to do

The stop-position feature must be separated from the other features by identifying its actual UV island(s) in the GE_LINE atlas and matching those UV regions to the connected source geometry. Remaining ribbon-shaped components can then be converted to `.lin` resources after extracting their centrelines and cropping/remapping the corresponding atlas strip. The GE_LINE DDS is not currently present in the linked repository: its current root listing contains `VHHH.bgl`, `models.BGL`, and `VHHH_GE_NUM.PNG.DDS`, but not `VHHH_GE_LINE.dds`. No atlas coordinates are guessed in this release.

#### Regression coverage

- Generic GE_LINE mesh/material remains ungrouped.
- Compact `GELINE` texture alias remains ungrouped.
- Explicitly named aircraft stop-position geometry still groups when it shares the GE_LINE texture.

#### Validation

Source-level assertions, version metadata, shell syntax, and ZIP integrity should be checked. Rust compilation/tests and simulator placement remain unverified where Cargo is unavailable.

### 0.7.50 — MSFS2XP 0.7.50 — shared GE_NUM/GE_LINE atlas correction (patch note)

The user's clarification establishes that `VHHH_GE_LINE` is the converted/renamed form of `VHHH_GE_NUM.PNG.DDS`; it is not a missing, independent line texture. The same atlas may be referenced by ordinary painted linework and by aircraft stop-position artwork.

#### Fix

`grouped_gate_marking_kind` now considers only semantic library, mesh, and material names. It no longer scans the base-colour image filename to decide that an entire mesh is a gate-number object. This prevents a generic line mesh using the shared GE_NUM/GE_LINE atlas from being moved and grouped as one gate-number marking. Explicitly named `GE_num` meshes and explicitly named stop/hold meshes continue to be grouped.

#### Regression coverage

A test now verifies that a generic mesh with `VHHH_GE_NUM.PNG.DDS` as its base-colour texture is not classified as `GateNumber`. Existing positive tests continue to cover an explicitly named `vhhh_GE_num` mesh and explicit stop-position/hold names sharing the atlas.

#### Scope

This release corrects the shared-atlas misclassification. It does not yet implement per-island UV recognition of the stop-position symbol or centreline extraction for projected-mesh ribbons into custom `.lin` resources. Those operations need UV/geometry analysis of the specific source mesh and must not be inferred from the atlas filename alone.

### 0.7.51 — MSFS2XP 0.7.51 — UV-island ground-marking decomposition (patch note)

#### Purpose

`VHHH_GE_LINE` is the converted version of `VHHH_GE_NUM.PNG.DDS`. It is a shared atlas for gate identifiers, aircraft stopping-position artwork and other airport linework. The atlas name is only used to enable a mesh-decomposition pass; it does not classify the whole mesh as one type of marking.

#### Changes

1. **UV-island segmentation.** Triangle components are joined only when the shared edge agrees in both source X/Z position and UV coordinates. A UV seam or contact across two different atlas charts therefore remains a separate feature.
2. **One gate identifier per OBJ.** Compact glyph components are grouped with a principal-axis footprint so diagonal text is supported. The grouping is deliberately bounded by a 0.55 m edge gap, at most sixteen fragments and a 5.2 m full major span; this replaces the former airport-scale distance heuristic. A normal N24R-style identifier is emitted as one centred OBJ8 object.
3. **Aircraft stopping-position objects.** Short, elongated ribbon components within 3.5 m of a gate identifier are assigned to that identifier's stop-position group. Small adjacent cap/tick components are included only when they touch a selected stop ribbon. Each stop group is separately centred and placed through the same MSFS mesh frame and heading as the source projected mesh.
4. **Custom line extraction.** Remaining thin, elongated components are measured along their principal axis, converted to a medial path, and emitted as open DSF line features referencing package-local `.lin` definitions. Their standalone texture is cropped from the source atlas UV island; UV/centreline covariance determines whether the crop needs a quarter turn or vertical flip. The `.lin` uses S across the line and T along it, without `MIRROR`. X-Plane `.lin` resources do not have a night-light channel; the existing apt.dat light-row conversion remains a separate path and is not replaced by this mesh-line conversion.
5. **Safe fallback.** If a component is ambiguous, has no valid centreline, uses an unusable UV crop, or the source texture cannot be decoded, its triangles remain in the textured polygon fallback. This prevents data loss, but means a few irregular ribbons may still appear as polygons until their topology can be treated explicitly.

#### Diagnostics

The objects report now includes:

- `projected_mesh_gate_identifier_objects`
- `projected_mesh_aircraft_stop_objects`
- `projected_mesh_custom_lines`

The log includes per-model counts of gate groups, stop groups, extracted line features and residual triangles.

#### Validation

Static review, version consistency, shell syntax and ZIP integrity were checked in the packaging environment. `cargo test` and the Apple Silicon binary build were not run because the Rust toolchain is unavailable here. Run the included Mac builder, which runs the full test suite before creating the app. Then convert VHHH and inspect the new report and the simulator result; in particular, verify that the stop-position OBJ is centred over its yellow underlay and that the remaining line features use the correct atlas crops.

### 0.7.52 — MSFS2XP 0.7.52 — gate glyph grouping-gap regression fix (patch note)

#### Failure addressed

The 0.7.51 test `gate_glyph_components_are_grouped_into_one_spatial_object_per_mark` expected two 0.7 m glyph quads at source X positions 0 and 2 to join at placement scale 0.5. Their source-space edge gap is 1.3 m, which becomes 0.65 m physically. The 0.7.51 gate-label join limit was only 0.55 m, so the components remained in two clusters and the test returned 2 instead of 1.

#### Change

- Raise the gate-glyph physical join threshold from 0.55 m to 0.70 m.
- Keep the threshold scale-aware: it is converted to source units by `bounded_oriented_marking_clusters`.
- Retain the maximum 5.2 m principal-axis span, 1.75 m cross-track span and 16-fragment cap. This remains bounded grouping, not the previous airport-wide 80 m grouping.
- No changes to UV values, OBJ positioning, aircraft stop-position classification, custom `.lin` extraction, texture cropping or polygon fallback.

#### Validation

The affected test's geometry gives a 1.3 m source gap: at scale 1.0 it exceeds the 0.70 m physical threshold and remains split; at scale 0.5 the physical gap is 0.65 m and joins. This is the precise behavior asserted by the existing regression test. Static version/manifest and archive checks were performed. Cargo and rustc are not installed in this environment, so `cargo test` and compilation could not be run here.

### 0.7.53 — 0.7.53 — VHHH shared-atlas routing and gate grouping correction (patch note)

#### Why 0.7.52 still produced the wrong output

- `is_shared_ground_marking_atlas()` inspected only the library name and material base-colour texture. The VHHH asset identifies its atlas mesh as `vhhh_GE_num`, while the library name is `VHHH_GE07` and the material name can be generic. As a result, the mesh could bypass the mixed-atlas pass and fall back to the legacy draped `.pol` path.
- The gate-glyph candidate bounds and join gap were tuned to small synthetic quads, not the larger, independently placed VHHH glyph tiles. This could split one identifier such as `R17` into several OBJ instances.
- The line extractor rejected narrow atlas UV islands below a 0.002 UV span and rejected short/narrow source ribbons before attempting a crop.
- If a shared atlas had no candidates accepted by the heuristics, the conversion silently fell through to the legacy polygon-only path.

#### Changes

- Detect the shared GE atlas from library, mesh, material, and texture names. In particular, `vhhh_GE_num` now activates the mixed-atlas analysis even when the material texture field is not populated at that stage.
- Increase the compact-glyph physical envelope to accommodate full character tiles and group aligned glyph islands with a bounded 1.45 m join gap, 7.5 m full-label span, 2.25 m cross-track span, and 24-island limit. The bound remains specific to one identifier and is not an airport-wide radius.
- Lower the minimum line-ribbon size and UV span so narrow taxiway/apron markings remain eligible for custom `.lin` extraction. The cropper now validates decoded pixel dimensions rather than relying on a fixed 0.002 UV threshold.
- Always keep a recognised shared atlas in the `Mixed` export path. Successfully identified gate labels, aircraft-stop marks, and custom lines are removed from the residual; uncertain geometry remains visible as polygons rather than being dropped.
- Add regression tests for mesh-name atlas detection, a vertical `R17`-like group beside a remote gate, and a narrow projected ribbon eligible for custom-line extraction.

#### Output expectations

- Each detected gate identifier is emitted as a single grouped draped OBJ per material/alpha texture group.
- Aircraft stopping-position components assigned to a gate remain grouped as separate OBJ resources.
- Remaining elongated atlas ribbons are emitted as package-local `objects/lines/*.lin` definitions with cropped PNG textures and open DSF line paths.
- Unclassified or undecodable artwork stays in the polygon fallback and is reported; the converter does not silently discard it.

#### Validation

Source-level checks and archive integrity were performed. Rust compilation, the Rust unit suite, and X-Plane simulator verification were not available in the build environment and remain required before treating this build as verified.

### 0.7.54 — 0.7.54 — VHHH stop objects and Bezier ground lines (patch note)

This patch addresses two remaining GE shared-atlas problems:

1. **Stop-position artwork is object geometry.** The mixed-atlas route is unconditional for recognized VHHH GE atlas meshes. Short/wide stop bars can be detected without a nearby label. Any geometry that remains unclassified after extracting `.lin` paths is grouped into draped OBJ8 objects rather than passed to `.pol` output. Nearby stop details are kept with their bar in one object group.
2. **Custom line geometry uses appropriate path complexity.** Straight centreline samples are reduced with Ramer-Douglas-Peucker; curved samples retain shape changes and receive X-Plane Bezier handles. The DSF writer emits two coordinate planes for straight `.lin` paths and four for Bezier `.lin` paths.

Line crops that cannot be resolved are preserved as OBJ geometry, not lost or exported as `.pol`. When the texture resolver cannot locate a residual component's atlas image, its OBJ is still emitted as untextured geometry rather than dropping the component. Ordinary line ribbons whose atlas crops resolve are emitted as package-local `.lin` + PNG assets.

**Validation limitation:** this environment has no Rust toolchain, so `cargo test`, compilation, and the Apple Silicon builder could not be run. The actual VHHH BGL/DDS files are not mounted in this session; a conversion and X-Plane visual check against the airport remains necessary. Do not treat this archive as a simulator-verified fix.

### 0.7.55 — 0.7.55 — curve-aware shared-atlas line extraction (patch note)

This patch builds on 0.7.54 without changing its gate-identifier OBJ grouping or aircraft stopping-position OBJ fallback. It broadens custom `.lin` detection for genuine narrow ribbons whose overall PCA bounding box is broad or nearly square, as happens with arcs, hooks and closed curved paths. The new test measures ribbon width and centreline length from triangulated surface area and outer boundary perimeter rather than relying only on a global major/minor-axis ratio.

The medial-path sampler now uses estimated path length to choose its sampling density and follows both sides of a curved ribbon where cross-sections split into separate branches. It joins branches at a naturally shared end for open U-shaped paths, recognises closed ribbons from their two boundary loops, and avoids inventing a straight chord across the gap of an open C-shaped path. The existing Ramer-Douglas-Peucker simplification and Bezier-handle output remain in place.

The established stop-position detection rules are deliberately preserved: the wider curve-aware test runs only after the old stop-position checks, so it cannot reclassify the detected gate stop bars as lines. Unconverted or untexturable candidate geometry continues to be preserved as draped OBJ objects, not discarded or sent to `.pol` output.

The atlas texture lookup also strips both `/` and `\` path separators explicitly. This matters when the MSFS GLB retains a Windows-style relative texture URI but MSFS2XP is running on macOS/Linux: the host `Path::file_name()` would otherwise fail to find the same texture in the package index. A regression fixture now uses a Windows-style material path.

Additional warnings now state whether a line candidate failed medial-path extraction or atlas texture resolution/cropping, including its mesh index, triangle count and UV bounds. This makes remaining OBJ fallbacks diagnosable from the conversion log.

**Validation limitation:** the source and tests were reviewed, but this environment has no Rust compiler or Cargo, so tests and compilation could not be executed. The real VHHH model/DDS are not mounted in this session; a fresh airport conversion and X-Plane visual check are still required.

### 0.7.56 — 0.7.56 — cubic line fitting and compact marking objects (patch note)

This update builds on 0.7.55 and retains the existing gate-number grouping and aircraft stopping-position OBJ path.

#### Curve paths use fitted cubic Beziers

The previous pipeline simplified a dense centreline as a polyline with a small Ramer–Douglas–Peucker tolerance, then derived Bezier handles from the already-simplified points. This kept too many line nodes and lost useful endpoint tangent information.

The new path fitter recursively fits cubic Bezier segments to the original dense centreline. Endpoint tangents are taken from the dense samples, and the two handle lengths are solved by least squares. A segment is subdivided only when its fit error exceeds the configured tolerance. Closed loops are divided into four arc-length quadrants before fitting, avoiding a degenerate single cubic with coincident endpoints. Straight paths retain the compact straight-line DSF representation.

#### More linework reaches custom `.lin` output

The shared-atlas line filter now admits somewhat wider and less globally elongated ribbons after the established gate-label and stop-position tests have run. Compact square-like islands are explicitly excluded from line conversion, so they remain object artwork. The `.lin` texture cropper now tries both the resolved mesh texture-group name and the GLB material URI, including package-relative paths and basenames. This addresses GLB files whose texture is represented only in the mesh texture key.

#### Compact markings become OBJ objects

For non-atlas near-planar marking meshes, compact isolated islands up to 1.6 m in footprint are intercepted before the generic polygon exporter and written as draped OBJ8 objects, retaining original triangles and UV coordinates. Their original projected-mesh layer is preserved. The remaining geometry continues through the existing polygon path. In the shared VHHH atlas path, compact unclassified artwork remains in the existing residual OBJ fallback; no shared-atlas triangles are sent to `.pol` output.

#### Validation

Added/updated source tests for cubic fitting of a quarter-circle, compact closed-loop anchor counts, compact-square OBJ classification, and texture lookup through a mesh texture-group override. This environment does not have Rust/Cargo installed, so compilation and execution of the Rust test suite could not be performed here. A real VHHH conversion and X-Plane visual check are still required.

### 0.7.57 — MSFS2XP 0.7.57 — curve-node budget, line candidates and small marking objects (patch note)

#### Changes

#### Curved custom lines
- Replaced recursive unbounded splitting with an error-driven segmentation pass capped at six cubic spans (seven DSF anchors).
- Smooths only small cross-section sampling ripples, preserving genuine sharp corners.
- Estimates endpoint tangents over multiple samples instead of a single noisy adjacent sample.
- Straight paths still emit only their two endpoints; curved paths retain X-Plane four-plane Bezier line data.
- Raises the line-fit tolerance based on source stroke width so the output describes the painted curve rather than individual triangulation fluctuations.

#### More linework becomes `.lin`
- Reduces the global-aspect threshold for candidate ribbons and accepts shorter/wider ground strokes.
- Lowers the centreline extraction minimum length and uses more samples for short/curved components before fitting.
- Keeps gate labels, stopping-position bars, and compact square/stencil artwork excluded from ordinary line classification.
- If a candidate cannot be extracted or its atlas texture crop cannot be resolved, its source geometry remains an OBJ; it is not discarded.

#### Small compact objects
- Compact isolated marking islands are extracted before the generic polygon path.
- This also runs for pavement-classified meshes, but uses a much stricter size/aspect/triangle envelope there to avoid promoting larger pavement pieces.
- The existing shared VHHH atlas OBJ routing, gate-number grouping and aircraft stopping-position OBJ path remain unchanged.

#### Validation limits

- Source inspection and static consistency checks only.
- The environment does not contain `cargo`, `rustc` or `rustfmt`, so Rust compilation and unit tests could not be run.
- No fresh VHHH BGL conversion or X-Plane simulator validation was possible in this session.

### 0.7.58 — MSFS2XP 0.7.58 — atlas scoping and connected ground lines (patch note)

#### Classification safeguards

The shared VHHH ground-marking pass is now restricted to texture groups whose resolved texture path, mesh name, material name or base-colour texture identifies the GE_NUM / GE_LINE atlas. The old library-name fallback is retained only when there is exactly one texture group. This prevents a GE atlas reference in one part of a library model from making unrelated asphalt / concrete meshes eligible for line extraction.

Only atlas texture groups are passed through the gate / stopping-position / custom-line analyser. Non-atlas texture groups remain in the ordinary projected-mesh pavement / marking export path. Gate identifier objects and aircraft stopping-position OBJ extraction are kept intact.

#### Line recognition and connection

Custom line extraction now requires a clean one- or two-loop ribbon boundary and tighter physical bounds. It no longer falls back to a principal-axis rectangle for irregular components; uncertain shapes stay on the OBJ fallback instead of being converted into `.lin` resources. Thin strokes close to a recognised gate identifier are protected as part of that identifier rather than becoming line features.

Within an atlas texture group, source meshes are combined for analysis only when their material and moving-part identifiers match. This lets the analyser see markings split across distinct MSFS mesh primitives. Separate ribbon islands can then be linked when their endpoint gap, local width, UV neighbourhood and outward tangents support a continuation. Reciprocal unique-nearest matching is retained to avoid merging ambiguous crossings or branches.

The previous six-span / seven-anchor Bezier cap, curve smoothing, compact marking OBJ handling, gate-number grouping and stopping-position OBJ routing are retained.

#### Regression fixtures added

- GE atlas texture group is selected, while asphalt texture group from the same model is excluded.
- A thin gate-number stroke near a compact character joins the gate label and is not emitted as `.lin`.
- A broad atlas patch is not emitted as `.lin`.
- Two small-gap line segments originating in different source meshes but sharing a material / animation part are combined and linked.

#### Validation limits

This source package was checked for archive integrity and shell-script syntax. Cargo / rustc are unavailable in this environment, so Rust compilation and unit tests could not be executed. No VHHH BGL / model conversion or X-Plane simulator load was run. The attached `Pasted text.txt` is apt.dat-style airport layout data (including `110` pavement records and `120` lighting-line records), not the custom DSF line / object export log needed to verify the generated geometry in the simulator.

### 0.7.59 — MSFS2XP 0.7.59 — line endpoint seam connection fix (patch note)

#### Fix

- Cross-section sampling places its first and last centreline samples at interval midpoints. This shortened open ribbon paths by approximately half a sample step at each end.
- Two source-mesh line pieces with a small geometric seam could therefore exceed the endpoint-link distance threshold even when their physical end caps were close enough to connect.
- Open ribbons with one boundary loop now extend their endpoints to the measured principal-axis end planes by following the local endpoint tangent. Extrapolation is bounded to 1.25 sample steps and requires a tangent sufficiently aligned with the principal axis.
- Closed loops and near-perpendicular/ambiguous endpoint tangents are not extrapolated. The existing UV tile, ribbon-width, direction, reciprocal-nearest and ambiguity guards remain unchanged.

#### Regression coverage

- Strengthened `touching_line_segments_across_source_meshes_are_connected` to assert that the centreline reaches the source ribbon end caps before testing that the two pieces merge.

#### Validation

- Source-level regression assertion added. Rust/Cargo tests and compilation must be run in a Rust 1.88+ environment; no Rust toolchain is available in the current build environment.

### 0.7.60 — MSFS2XP 0.7.60 — End-cap tangent direction correction (patch note)

#### Failure addressed

The 0.7.59 `touching_line_segments_across_source_meshes_are_connected` test
reported that the final sampled centreline point remained at
`[1.9166666, 0.06]` instead of reaching the ribbon end cap at `x = 2.0`.

#### Root cause

The endpoint extension helper computed `neighbour - point` for both ends.
That vector points forward at the first endpoint, but backward at the last
endpoint because the last endpoint's neighbour is the preceding sample. The
last extrapolation was therefore rejected by the forward-distance guard.

#### Fix

The helper now constructs a forward centreline tangent at both ends:
- first endpoint: `neighbour - point`, with a negative extrapolation distance;
- last endpoint: `point - neighbour`, with a positive extrapolation distance.

The existing bounded extrapolation distance, minimum axis-alignment test,
closed-loop exclusion, and reciprocal endpoint-matching rules are unchanged.
The regression test already checks both exact end-cap positions and the merge
into one connected line component.

#### Validation

Source-level checks and a numerical reproduction of the fixture are included
in the release review. The Rust test suite must still be run with Cargo on the
build machine; this environment does not have `cargo` or `rustc` installed.

### 0.7.61 — MSFS2XP 0.7.61 — GE-atlas line recovery and stop-marking separation (patch note)

#### Why many painted lines were still OBJ objects

The VHHH GE-atlas analyser used an overly narrow ribbon gate: it required a clean 1- or 2-loop boundary, at least 0.30 m length, a maximum 0.42 m width and a length/width ratio of at least 4. Some MSFS exports contain T-junctions / duplicated boundary edges or slightly wider apron markings, so genuine line islands remained in the residual OBJ group.

A second source of false OBJ classification was the stop-position rule. It treated any elongated component up to 12 m long and within 6 m of a gate identifier as a stop-position marking. That could capture ordinary apron/taxiway linework near a stand.

#### Changes

- Broadened clean-boundary ribbon recognition to accept short connectors/dashes (0.12 m minimum), 0.012–0.62 m widths and ratios from 3:1, while retaining the atlas-only analysis and the compact-island/gate-number exclusions.
- Added a strict PCA+UV fallback for line strips with non-manifold/interrupted boundaries: physical major dimension at least 0.55 m, width 0.012–0.30 m, aspect at least 5:1, and UV aspect at least 2.5:1.
- When the boundary graph is invalid, centreline width now comes from the measured physical cross-axis width rather than a potentially corrupted perimeter estimate.
- Reduced the near-gate exclusion to near-contact (0.12 m); recognised glyph strokes remain protected by the existing gate-label clustering and stroke attachment.
- Restricted gate-adjacent stop-bar association to short (<=5.5 m), broad (>=0.10 m) components within 1.8 m of a gate label. Standalone stop bars remain OBJ groups but are restricted to short, broad islands (<=6.5 m; >=0.18 m width).
- Added debug diagnostics for elongated atlas islands that still fall back to OBJ, reporting the geometry dimensions, ribbon estimate, boundary-loop count and UV aspect. Existing warnings continue to report centreline fitting and texture-crop failures.

#### Regression coverage added

- A non-manifold narrow ribbon is admitted through the strict PCA+UV fallback.
- A wider apron ribbon is admitted as a custom line.
- A long narrow line passing close to a gate identifier remains a line, rather than being absorbed into the stop-position OBJ group.
- Existing broad-patch, gate glyph, stop-position, Bezier-node-budget and endpoint-seam fixtures are retained.

#### Validation limits

The source and package metadata were updated. This environment does not contain `cargo` or `rustc`, so the Rust test suite and compiler could not be run here. No fresh VHHH scenery conversion or simulator test was performed.

### 0.7.62 — MSFS2XP 0.7.62 — curved, double-edge and broken-line extraction (patch note)

#### Changes

- Do not reject a short curved line solely because its PCA bounding box is compact. The compact-artwork guard now checks the ribbon's surface-area/perimeter dimensions as well; a genuinely narrow curved ribbon can proceed to `.lin` extraction even when its local footprint resembles a small patch.
- Improve shared GE-atlas line recognition for short dash islands, narrow edge strokes, and wider double-edge markings. The clean-boundary route now accepts shorter strips and the non-manifold/multi-loop route accepts a broader but still elongated physical envelope with supporting UV/PCA checks.
- Permit strongly elongated single-triangle atlas islands to be classified as broken-line dashes, while retaining stricter physical and UV elongation tests for this exceptional case.
- Trace the medial path of a single-loop open ribbon by pairing its two boundary chains. This avoids PCA chord-like paths on U-shaped, hook-shaped, and curved edge markings and includes the actual end caps.
- For multi-loop tracks, retain the full across-track envelope when deriving the line texture width rather than exporting only one of the parallel rails.
- Preserve compact squares, gate-number glyphs, and ordinary non-atlas pavement through their existing object/pavement paths. Existing gate grouping, stopping-position OBJ output, Bezier node budget, and endpoint seam matching are unchanged.

#### Regression fixtures added

- A tightly curved short connector whose PCA box meets the old compact-artwork guard but whose surface/perimeter measurements clearly describe a ribbon.
- A pair of parallel edge strokes and multiple independent short dash islands, all required to produce line centrelines and enter the `.lin` candidate set.
- A single-triangle dash with strong physical/UV elongation, paired with a compact triangular symbol which must remain artwork.
- An open curved semicircular ribbon whose centreline must follow the curve and simplify to no more than seven Bezier anchors.

#### Validation limitation

The source package and build-script syntax are checked. This environment does not have Cargo or rustc, so the Rust tests and compilation could not be run here. The added regression tests therefore need to be executed on the user's Rust build environment, followed by a fresh VHHH conversion and X-Plane inspection. Line candidates whose atlas texture cannot be resolved or cropped continue to fall back to OBJ rather than being discarded.

### 0.7.63 — MSFS2XP 0.7.63 — taxi-path marking fallback (patch note)

#### Why this change was made

The Inspect output's `TAXI_PATH_MSFS` and `TAXI_PARKING` records carry semantic airport-path data that is independent of the projected-mesh / painted-line geometry. The converter already decoded these records into taxi nodes and taxi paths, including path kind, width, centreline flag, left/right edge styles, edge-light flags, and parking-path endpoints.

However, the line conversion code previously used `!ap.painted_lines.is_empty()` as a global switch: when an airport contained even one explicit painted-line record, unlit taxi-path centrelines and edges were suppressed everywhere. This discarded markings on taxi-path segments that did not have a corresponding PaintedLine record.

#### Changes

- Taxi-path centreline and edge flags now supplement explicit painted lines on a per-segment basis.
- A taxi-path marking is suppressed only when a painted line of the same role actually follows that centre/edge geometry (within 0.75 m for at least 90% of samples).
- Lit and unlit painted-line geometry both count as an existing marking for duplicate suppression. The previous separate rule for suppressing redundant light flags on unlit painted lines is retained.
- `EdgeLine::Dashed` now uses X-Plane apt.dat line type 2 (broken yellow) instead of type 9 (widely separated broken-double queue marking).
- `EdgeLine::SolidDashed` uses apt.dat type 5's matching broken+solid pair; the right edge is reversed so the solid stripe faces the taxiway interior.
- `TAXI_PATH_MSFS` parking paths continue to use the stand node supplied by `TAXI_PARKING` records, allowing centre/edge metadata on lead-in paths to be used under the same per-segment rule.
- Hold-short bar synthesis remains on its previous fallback path and is not duplicated when explicit painted-line records exist.

#### Regression coverage added/updated

- An unrelated or partial set of painted lines no longer disables unrepresented taxi-path centrelines and edges.
- A painted line that actually covers a taxi-path edge suppresses only that matching edge, not other path markings.
- Dashed taxi-path edges use broken-yellow line style.
- Solid-dashed edges use the broken+solid pair with the solid side facing the taxiway.
- Existing lit-flag handling, gate grouping, stopping-position OBJ routing, pavement scoping, UV handling, and projected-mesh line extraction are unchanged.

#### Validation

ZIP integrity and source-level consistency checks only. `cargo`, `rustc`, and `rustfmt` are not installed in the build environment, so the Rust tests and executable were not compiled or run. A fresh VHHH conversion is still required to verify how many actual taxi-path markings this recovers and whether any overlap with existing painted-line data needs a narrower tolerance.

### 0.7.64 — MSFS2XP 0.7.64 — missing taxi-path marking types (patch note)

#### Why the previous line recovery still missed markings

The BGL reader already parsed `TAXI_PATH_MSFS` and mapped path type 8 to
`PathKind::PaintedLine`. However, the airport line writer only processed
`Taxi`, `Parking` and `Path`. That silently excluded `PaintedLine`, `Closed`,
`Vehicle` and `Road` paths even though these records can carry centre-line and
edge-marking flags.

Microsoft's MSFS 2024 SimConnect facility definition lists the taxi-path types
including `8: PAINTEDLINE`, and exposes the centre-line, left/right edge,
lighting, width, start and end fields. The Scenery Editor documentation also
explains which path classes display centre and edge markings. See:

- https://docs.flightsimulator.com/msfs2024/flighting/programming-apis/simconnect/api-reference/facilities/simconnect_addtofacilitydefinition/
- https://docs.flightsimulator.com/html/Developer_Mode/Scenery_Editor/Objects/TaxiwayPath_Objects.htm

#### Changes

- Export centre-line markings from `PaintedLine` paths (type 8).
- Export visible centre-line markings for `Closed`, `Vehicle` and `Road` paths.
- Export edge markings for `Closed`, `Vehicle` and `Road` paths, while not
  inventing edge lines for `Path` or `Runway` types where MSFS does not display
  those edge markings.
- Suppress centre/edge light flags for `Path` and `Road` paths, because MSFS
  does not display those light options for those path classes.
- Use X-Plane white broken style 22 as the closest available representation
  for `Vehicle` and `Road` path centrelines; taxi, parking, path, closed and
  painted-line centrelines retain yellow style 1.
- Preserve `TAXI_PARKING` nodes as destinations of `Parking` paths. The parking
  records describe stand locations and names; the connecting `Parking` path,
  not the stand record by itself, supplies the lead-in line geometry.
- Retain the per-segment painted-line overlap check introduced in 0.7.63 so
  these additional path markings do not duplicate explicit painted geometry.

#### Important format distinction

These recovered path markings are emitted as standard `apt.dat` linear
features using X-Plane line-style codes. They are not custom DSF `.lin` texture
resources. The taxi-path records contain route endpoints and marking flags,
not the arbitrary curved texture/UV information needed to reconstruct every
custom painted-line mesh. Curved/decorative artwork without a corresponding
MSFS taxi-path flag still needs the separate painted-line or mesh extraction
pipeline.

#### Regression coverage

Added source tests for type-8 `PaintedLine` centre lines and `Closed`,
`Vehicle`, and `Road` centre-line output. Existing tests for per-segment
painted-line duplicate suppression, parking lead-in paths, stop-mark objects,
gate grouping, and line extraction are retained.

#### Validation status

Source-level review and packaging checks only. `cargo`, `rustc` and `rustfmt`
are unavailable in this environment, so the Rust test suite and a fresh VHHH
conversion have not been run. Treat this as an uncompiled source package until
the tests are run locally.

### 0.7.65 — MSFS2XP 0.7.65 — dedicated VHHH_GE06 line extraction (patch note)

#### Problem

The VHHH_GE06 model/library was not included in the converter's special ground-marking routing. The existing shared-atlas path only recognised GE07 / GE_NUM / GE_LINE identifiers. As a result, GE06's taxiway/apron painted-line geometry could fall through the ordinary projected-mesh path and be written as objects or polygons instead of custom `.lin` resources.

#### Changes

- Recognise `VHHH_GE06` from the library name, mesh/material names, and texture identifiers.
- Treat all texture groups belonging to a specifically named GE06 library as line-source groups, including groups with generic material names or unresolved texture-key names. This all-group fallback is limited to GE06; GE07 retains its texture-group isolation so unrelated pavement groups are not swept into the line analyser.
- Add a GE06-specific line-only classifier. It does not run gate-number or aircraft-stop-position heuristics. It accepts short dashes, narrow edge strokes, double-edge strips, and compact-footprint curves using geometry-derived ribbon length/width and a conservative PCA fallback.
- Preserve near-square patches as artwork rather than forcing them into `.lin` resources.
- Preserve every unconverted GE06 component as OBJ geometry if centreline fitting or texture-crop generation fails; residual GE06 triangles cannot silently fall back to `.pol` or be dropped.
- Add tests for multi-texture-group GE06 routing, short dashes, compact curves, square-patch rejection, and line-only analysis. Existing GE07 mixed-atlas tests remain in place.

#### Validation

- Source-level tests added; not executed in this environment because `cargo` and `rustc` are unavailable.
- Apple Silicon build script syntax checked with `bash -n`.
- ZIP integrity checked after packaging.
- A fresh VHHH conversion and X-Plane visual check are still required. The package does not claim simulator verification.

### 0.7.66 — MSFS2XP 0.7.66 — split-handle-safe Bezier line export (patch note)

#### Problem

Some curved ground markings were visibly wrong even though the centreline fit itself had selected useful anchor points. The exporter fitted each cubic span independently, then collapsed the incoming and outgoing controls at every shared anchor into one averaged handle. That only works when the two controls are mirror images. At a sharp or asymmetric join, averaging changes both fitted curves and can make the resulting line deviate from the source ribbon.

#### X-Plane format finding

The WED manual describes a split/broken Bezier node as a node with two independently movable control handles. The WED `Edit > Split` command is different: it inserts an additional node between selected nodes. Painted `.lin` paths are stored in DSF with either two coordinates per point (straight) or four coordinates (longitude, latitude, control longitude, control latitude) for Beziers. The line representation used here supplies one control coordinate per node, so a WED-style independent pair of handles cannot be faithfully represented at an interior node in one `.lin` chain.

The exporter therefore uses a safe split-path workaround: adjacent cubic spans stay in one `.lin` chain when their handles can be represented as a normal mirrored node. When they cannot, the chain is broken into two open `.lin` features that share the same exact endpoint. Each feature then owns its endpoint handle independently. No zero-length duplicate vertices are inserted into a line path.

#### Changes

- Retain both independently fitted cubic controls for every span; do not average them before determining whether a join is representable.
- Coalesce adjacent spans only when the incoming and outgoing handles are close enough to be mirror images around the shared anchor.
- Split at asymmetric joins into separate open line features with identical shared endpoints and independent endpoint handles.
- Keep normal smooth joins in one line feature, preserving texture phase and avoiding unnecessary path fragmentation.
- Retain the existing six-span fitting ceiling, straight-line compact output, GE06/GE07 routing, gate-number grouping, stopping-position OBJ handling, and pavement safeguards.

#### Tests added/updated

- A sharp-corner test verifies asymmetric handles become two line features with an exact shared endpoint and separate endpoint control points.
- A smooth mirrored-handle test verifies compatible spans remain one continuous line feature.
- Curved, closed, noisy, and straight fitting tests now validate the split-path output and retain the bounded span count.

#### Validation

- ZIP integrity and Apple Silicon build-script shell syntax are checked when packaging.
- Rust compilation and Cargo tests were not run in this environment because `cargo` and `rustc` are not installed.
- A fresh VHHH conversion and X-Plane visual inspection are still required. In particular, inspect joins where a curve transitions into a sharp turn: these are the locations where a path may now be split into separate `.lin` features.

### 0.7.67 — 0.7.67 — Bezier coordinate order and coincident line joins (patch note)

#### Coordinate order

- Added `dsf::LonLat` with named `longitude` and `latitude` fields for every DSF Bezier anchor and control point.
- Centralized mesh-local X/Z to geographic conversion and use the same helper for vertices and controls.
- The X-Plane `.lin` specification's four-plane order is longitude, latitude, control longitude, control latitude; serialization uses that exact named-field order.
- Corrected the more important handle-placement defect: the fitted cubic's final handle is C2 (incoming), but DSF stores the node's outgoing handle. The exporter now reflects C2 through the endpoint before storing it. This keeps the control handle on the correct side of the node.
- Added regression checks with Hong Kong-like values (longitude around 114, latitude around 22), including a 90-degree heading rotation, which make a transpose immediately visible, and explicit checks that terminal C2 handles are reflected before serialization.

#### Coincident line segments

- Before DSF point-pool construction, join open line features when their end vertices meet within a 20 cm MSFS export-seam tolerance, use the same `.lin` definition, and have an unambiguous continuation. A mutual unique-endpoint check protects branches, and the seam vector must broadly follow the line direction so parallel double-edge rails are not stitched together; only near-complete reversals are rejected so strong curves can continue. Handle values are collapsed to one mirrored node only when they agree within 5 mm; larger differences use split-node duplicates.
- A normal common endpoint is emitted once; if the incoming/outgoing handles are split, WED-style coincident anchors are emitted inside the same line command to preserve both handles. Open Bezier endpoints retain WED's duplicated anchor records.
- Compatible Bezier joins use one normal node. Incompatible/split handles are preserved in one line feature using the same coincident-point triple encoding used by X-Plane WED (reflected incoming handle, anchor, outgoing handle); one-sided split nodes use two coincident records.
- Generated atlas line resources are deduplicated by their actual oriented pixel crop and serialized scale. Identical crops reuse the same `.lin` definition index, enabling the DSF endpoint merger to join separate geometry fragments with the same appearance.
- A mutual unique-endpoint test prevents accidental merging at branch junctions. Closed lines and different `.lin` definitions are not merged.
- In GE06 only, same-texture-group meshes split across material records are combined for line topology, allowing the existing endpoint linker to join their fragments before creating the line texture. GE07 and ordinary pavement/material handling are unchanged.

#### Validation

- Added tests for named control-plane order, local-to-geographic control conversion after heading rotation, reflected terminal handles, straight coincident path merging, three-segment chaining across export seams, parallel double-edge separation, reversed source-path merging, WED triple-node serialization for split Bezier handles, one-sided split-node serialization, repeated line-resource reuse, and GE06 cross-material mesh stitching.
- Rust compilation and Cargo tests require the user's Rust 1.88+ toolchain; they are not run in this environment.

### 0.7.68 — 0.7.68 — Bezier span accounting and local seam snapping (patch note)

#### Curved-ribbon regression tests

The two curve tests were measuring `points.len() - 1`. That incorrectly counted the intentional coincident DSF records used by X-Plane/WED to encode Bezier handles at open endpoints and split nodes. For example, the WED sequence can contain repeated copies of an anchor even though they represent one Bezier join, not another geometric span.

Both tests now count only adjacent anchors whose coordinates differ. This checks the actual number of cubic spans emitted by the fitter against its six-span cap, while retaining the required WED control records and the existing control-handle assertions. The curve-fitting algorithm itself is unchanged.

#### Multi-segment seam regression

The multi-segment join previously snapped a downstream endpoint by translating the *entire* downstream path and every control point. In a chain of three source chunks, the second join therefore translated the already-joined downstream tail a second time. That accumulated correction moved the final endpoint, causing the `joins_a_multi_segment_chain_across_small_export_seams` assertion to fail.

The join now translates only the coincident start-anchor records and their attached control handles. All following anchors and their handles remain fixed. Shifting the outgoing handle with its anchor preserves the local tangent, while the final point of the downstream path remains at its source coordinate. This still emits one connected DSF line command and retains WED split-node encoding where handles differ.

#### Retained behaviour

- DSF coordinate plane order remains longitude, latitude, control longitude, control latitude.
- The six-cubic fit ceiling and WED coincident-node representation are unchanged.
- The 20 cm maximum export-seam tolerance, direction checks and mutual unique-endpoint branch protection remain unchanged.
- GE06/GE07 classification, gate-number grouping, stopping-position OBJ output, pavement safeguards and taxi-path marking recovery are unchanged.

#### Validation

- Added/updated assertions for actual (non-zero) Bezier anchor transitions, open and closed curved ribbons, and preservation of both final longitude and latitude across a three-segment seam merge.
- ZIP integrity and build-script shell syntax are checked for this package.
- Rust compilation and Cargo tests could not be executed in this environment because `cargo` and `rustc` are not installed. Run the three previously failing tests and the full library suite with the project's Rust 1.88+ toolchain.

### 0.7.69 — MSFS2XP 0.7.69 — runway numbers and direction arrows remain OBJ artwork (patch note)

#### Scope

This is a deliberately narrow GE06 classification change. It does not change
Bezier fitting, line connectivity, GE07 gate/stop classification, pavement
routing, or taxi-path export.

#### Change

GE06 components whose mesh names identify directional arrows/chevrons or
runway-number/designator artwork are excluded from custom `.lin` extraction.
They remain in the unconsumed marking geometry and therefore follow the
existing OBJ artwork export path. Ordinary taxiway/apron line meshes are not
excluded by generic `runway` or `taxiway` naming alone.

#### Regression coverage

Added name-classification coverage for direction arrows, arrowheads, runway
numbers, runway designators, and ordinary edge/centre/broken-line names.

#### Validation

Source package only. Rust compilation and Cargo tests must be run in an
environment with the required Rust toolchain.

### 0.7.70 — MSFS2XP 0.7.70 — GE06 runway digits and direction arrows remain OBJ artwork (patch note)

#### Why 0.7.69 did not work

The 0.7.69 guard inspected only `mesh.name`. The supplied Inspect screenshots show runway digits and an arrow represented in generic GE06 mesh components, so those names did not match and the permissive geometry classifier still treated their strokes as ribbons.

#### Changes

- Check mesh, material, and material base-colour identifiers for explicit arrow / runway-designator names.
- Detect one-ended arrowhead flares from cross-sectional widths along the component's principal axis, so generic mesh names do not defeat the exclusion.
- Reject broad runway-number glyph components using physical width measurements.
- Keep uniform-width taxiway/apron ribbons eligible for `.lin` conversion.
- Scope all changes to the VHHH_GE06 line-only classifier. No GE07, taxi path, Bezier, seam joining, pavement, or stopping-position code was changed.

#### Regression coverage

- Generic-name connected arrow silhouette remains an OBJ.
- Generic-name broad runway glyph remains an OBJ.
- Generic-name uniform-width line remains eligible for `.lin`.

#### Validation

Source package only. The available environment has no Rust/Cargo toolchain, so compile and Cargo test execution must be performed on the user's build machine.

### 0.7.71 — MSFS2XP 0.7.71 — correct over-broad GE06 artwork rejection (patch note)

#### Root cause in 0.7.70

The new `component_is_broad_glyph_artwork` guard rejected a component whenever its boundary-derived width exceeded 0.70 m **or** its PCA minor dimension exceeded 0.90 m. Those tests were too broad: double-edge line ribbons and curved line components can have wide aggregate/PCA footprints even though their actual ribbon width remains consistent. The arrow detector also accepted a broad internal cross-section without requiring a sharp taper at the actual arrow tip.

#### Changes

- Remove the unconditional PCA-minor-width glyph rejection.
- Recognise broad runway-number decal candidates only when the boundary-derived geometry is moderate in size, broad, and has a low length/width aspect ratio. Long, elongated line ribbons are no longer rejected solely because they exceed 0.70 m in effective width.
- Require a one-ended arrow signature with a narrow shaft, a broad shoulder, and a clear terminal taper.
- Keep named arrow/runway-number/material hints and the fix scoped to the GE06-specific analyser.
- Add regression tests for a wide elongated line and a constant-width semicircular ribbon.

#### Preserved

No changes to GE07 gate-number grouping, aircraft stopping-position OBJ export, taxi-path markings, DSF Bezier serialization, line endpoint merging, or pavement handling.

#### Validation

The source archive and shell build script are checked. This environment has no `cargo` or `rustc` executable, so the Rust tests and native build cannot be run here.

### 0.7.72 — MSFS2XP 0.7.72 — direction arrows, runway artwork and single-edge line style (patch note)

This update targets three classification defects reported in the VHHH conversion.

#### Direction arrows remain OBJ objects

The GE06 classifier now uses a more tolerant cross-section profile to recognise a narrow shaft, widened arrow shoulder and pointed end even when the source triangles are unevenly tessellated. It also detects a separate small wedge/triangle at the endpoint of a line-like island; when the wedge is aligned with and adjacent to that island, both pieces are kept in the GE06 residual OBJ path rather than exporting the shaft as a `.lin`.

#### Runway-number artwork reaches the OBJ fallback

A GE06 identifier that survives only in the selected material/texture group is now sufficient to select the dedicated GE06 line-only analyser. The decision is made per selected texture group, not for every sibling material in a mixed model. This matters because the GE06 analyser writes all non-line residual artwork as OBJ geometry, whereas the generic mixed-atlas path can leave residual markings for polygon output. Irregular multi-contour glyphs also receive a PCA-envelope/fill-ratio safeguard when their boundary graph cannot provide a reliable ribbon measurement.

#### Single dashed edge lines

`PaintedLineKind::EdgeDashed` was mapped to X-Plane line code 9 (`WIDE_DOUBLE_BROKEN`). It now maps to line code 2 (`BOUNDARY`), the ordinary broken-line style. This prevents a single dashed edge marking from being emitted as a wide double-broken line.

#### Preserved areas

No changes were made to Bezier curve fitting, Bezier control-coordinate serialization, endpoint seam merging, GE07 gate-number grouping, aircraft stopping-position OBJ handling, or unrelated pavement-group selection. The GE06 texture-group selection specifically excludes sibling pavement groups unless they themselves carry the GE06 atlas identity.

#### Validation status

The package was checked for ZIP integrity and the Apple Silicon builder was checked with `bash -n`. Rust/Cargo are not installed in the authoring environment, so the new and existing Rust tests could not be executed and the program could not be compiled here. The new regression tests are included for the user-side `cargo test` run. A fresh VHHH conversion is still required to verify the actual airport output.

### 0.7.73 — MSFS2XP 0.7.73 — compile hotfix for 0.7.72 (patch note)

This is a narrowly scoped Rust type-correction release.

#### Compiler errors fixed

In `component_has_nearby_arrowhead_fragment`, `endpoint_distance` and `cross_distance` are `f64`, while the component dimension helpers return `f32`. The comparisons now explicitly convert `cap_major`, `line_width`, and `cap_minor` using `f64::from(...)`. The numeric thresholds and classification logic are unchanged.

The projected-line texture lookup now destructures the resolved tuple as `(_, source_path)` because the source name is not otherwise used. This removes the unused-variable warning.

#### Behaviour preserved

No changes are made to arrow/runway-object classification, dashed-edge style mapping, GE06 texture-group scoping, Bezier fitting or serialization, endpoint seam joining, GE07 gate/stop grouping, or pavement routing.

#### Validation

The compiler diagnostics supplied for 0.7.72 were traced to the two mixed-precision comparisons. This environment does not have `cargo` or `rustc`, so a local Rust build and test run could not be performed. Run `cargo test` on the target Mac before using the build.

### 0.7.74 — MSFS2XP 0.7.74 — runway markings and gate lead-in arrows as OBJ objects (patch note)

This release makes a targeted correction to the GE06 marking routing and runway paint decal export. The Bezier fitter, DSF line serialization, line endpoint joining, GE07 gate-number grouping, and aircraft stopping-position classification are not changed.

#### Runway artwork

- GE06 marking components are tested against the actual vertices of the component in the runway's rotated footprint. A component is diverted from `.lin` classification when any of its vertices lies on the runway, rather than relying on its centroid. This also catches long runway markings whose centroid lies beyond a runway end.
- The GE06-only runway artwork route has no short-marking/PCA-size cap. It is limited to the dedicated marking-atlas component path; it does not reclassify the airport pavement mesh.
- Residual GE06 runway artwork is exported through the existing grouped draped-OBJ writer on the `runways` layer.
- Flat-colour runway paint decals (`DecalKind::Paint` with `on_runway`) are emitted as draped OBJ geometry. They are no longer silently written as `.pol` when OBJ triangulation fails; conversion now reports a hard error rather than outputting the known-wrong polygon fallback.
- Runway decal triangulation uses `earcutr` for concave outlines. The optional feather ring no longer causes the main marking OBJ to fail if the ring cannot be built.
- Corrected the generated decal mesh's source-axis signs to account for OBJ8's X/Z negation. The emitted object therefore uses east-positive and south-negative coordinates instead of rotating the artwork 180 degrees.

#### Gate lead-in arrows

- GE06 gate approach components are checked by their nearest actual vertex to a gate stand, not by their centroid. This keeps a long lead-in shaft and a separately tessellated arrowhead out of `.lin` extraction when their geometry reaches the gate approach area.
- The approach check is limited to elongated, marking-sized components and gate parking records. Ordinary Bezier fitting and line joining are untouched.

#### Regression coverage

Added tests for long runway markings crossing the runway boundary with their centroid outside the runway, long gate lead-ins whose midpoint is far from the stand, concave runway-paint triangulation, and final OBJ8 runway decal axis orientation.

#### Validation limitation

The source archive and Apple Silicon build script are packaged. This environment does not have `cargo` or `rustc`, so Rust compilation and the complete test suite could not be executed here. Run `cargo test` before using the build for production conversion.

### 0.7.75 — MSFS2XP 0.7.75 — residual cluster diagnostic scope fix (patch note)

#### Problem

The 0.7.74 diagnostic summary referenced `residual_clusters` after the GE06/non-GE06 conditional. That variable was declared only inside the non-GE06 `else` block, so Rust correctly reported E0425.

#### Fix

Introduce `residual_object_group_count` before the conditional. The GE06 branch adds the number of runway-artwork clusters and other artwork clusters; the non-GE06 branch assigns the number of its residual clusters. The summary log reads this branch-independent value.

#### Behavioural scope

This is strictly a compile/scope correction. It does not alter the selection or export of runway artwork, gate-approach arrows, stop markings, gate identifiers, ordinary lines, polygons, or Bezier paths.

#### Validation

The undefined identifier is absent and the new counter is in scope at the diagnostic. ZIP integrity and shell-script syntax are checked. Cargo/rustc are not installed in this environment, so compilation and Rust tests could not be run here.

### 0.7.77 — MSFS2XP 0.7.77 — revert line regression; runway and gate-arrow objects (patch note)

#### Baseline

This release is based on 0.7.75, not 0.7.76. It intentionally restores the 0.7.75 projected-mesh cache key, which keeps the per-record placement context separate. The 0.7.76 placement-insensitive cache-key changes are not included. This restores the earlier line-classification path rather than reusing the 0.7.76 cache behaviour that changed some line results.

#### Runway markings

- Textured `DecalKind::Marking` decals whose footprint overlaps at least half of a runway's grown footprint are now identified as runway markings.
- They are converted to draped OBJ geometry using their actual triangulated outline and original UV coordinates, with the planned source/tinted/faded texture.
- They bypass `.pol` export. If triangulation or texture planning fails, conversion reports an error rather than silently writing the incorrect polygon fallback.
- Runway ground-surface overlays remain in the ground/pavement path; this change is limited to textured marking/stencil decals.

#### Gate arrows

- GE06 arrowhead/shaft association now searches across all meshes in the selected atlas groups, not only within the same glTF mesh. This covers the common case where the shaft and arrowhead are split into separate meshes/material islands.
- Both the arrowhead and its adjacent shaft are excluded from `.lin` extraction and remain on the OBJ artwork path.
- The existing gate-approach proximity check, arrow-profile checks and ordinary line classifier are otherwise unchanged.

#### Preserved

Bezier fitting, DSF control coordinates, line endpoint joining, GE07 gate-number grouping, aircraft stopping-position objects, and ordinary single/double line classification are taken from 0.7.75 without the 0.7.76 cache change.

#### Validation

Regression tests were added for runway footprint selection, UV-preserving runway marking OBJ export, and an arrowhead in a separate source mesh from its shaft. Cargo/rustc availability must be checked on the build machine; this environment does not provide the Rust toolchain, so a compile or test run cannot be claimed here.

### 0.7.78 — MSFS2XP 0.7.78 — projected-mesh cache and runway test fix (patch note)

#### Fixes

- Restore model-object sharing for ordinary projected meshes by omitting placement coordinates from their cache key. Small reusable objects now produce one OBJ with one DSF placement per record. Large models share one `BigMesh` entry, allowing the per-record tile serial to advance (`r1`, `r2`, ...).
- Preserve location-sensitive caching for actual GE06 sources because GE06 line/artwork classification uses the owning airport's runway and parking context. Detection checks the library model name, mesh name, material name, and material base-colour texture path; it does not assume the library name alone carries the GE06 identity.
- Update the soft-runway regression to assert the intended fill and feather-ring OBJ output. The old test still expected `.pol` decals even though runway paint had been diverted to OBJ in 0.7.74.

#### Deliberately unchanged

No changes to line extraction thresholds, Bezier fitting, DSF control-point serialization, endpoint joining, single/double line style classification, GE07 gate grouping, or stop-position classification.

#### Validation

The three reported test failures were traced to the projected-mesh cache key and a stale `.pol`-expecting test. This environment does not have Cargo/rustc, so Rust compilation and test execution could not be performed here. The archive and build-script syntax are checked separately.

### 0.7.79 — MSFS2XP 0.7.79 — GE06 texture-group scope fix (patch note)

#### Fix

A regression test exposed that a GE06 texture path was being treated as proof that the entire generically named GLB model was a GE06 line source. In a model containing both `VHHH_GE06` and an unrelated asphalt material, this promoted both texture groups into the line/OBJ fallback route.

The detection is now split into two responsibilities:

- **Whole-source classification:** an explicitly GE06-named library, or a semantically named GE06 mesh/material, may identify the source. A texture-path-only identity identifies the whole model only when it has one material slot.
- **Per-group classification:** for a generic multi-group model, the texture key, selected mesh names and selected materials decide whether that individual texture group belongs to GE06. The unrelated groups do not get promoted.
- **Cache context:** a separate broad identity check still notices a GE06 texture anywhere in the model, so the projected-mesh cache remains location-sensitive when the classifier uses runway/gate context.

#### Preserved behaviour

No changes to line geometry extraction, Bezier fitting, endpoint matching, line-style selection, runway-paint OBJ generation, arrow classification, GE07 gate-number grouping, or stopping-position output.

#### Validation

The source and regression assertion were updated. This environment does not provide `cargo` or `rustc`, so the Rust test suite and compilation could not be executed here. Run the previously failing test and then the full suite.

### 0.7.89 — MSFS2XP 0.7.89 — GE06 line recovery on the 0.7.79 baseline (patch note)

This release deliberately returns to the **0.7.79 source baseline**. It does not carry forward the later runway-footprint, gate-arrow, cache, or artwork-classification experiments. The only production changes are in the GE06 line-candidate classifier.

#### Line-classification changes

- Open, single-boundary GE06 ribbons are no longer rejected as broad glyphs solely because their width is between roughly 0.95 m and 2.8 m. The earlier width/bounding-box-only rule was incorrectly diverting some wide apron and edge lines into OBJ fallback.
- The broad-glyph guard now requires non-open boundary topology and an incomplete projected fill for its ribbon-shape shortcut. The existing PCA/fill test for compact multi-contour glyphs remains in place.
- GE06 ribbon eligibility is modestly widened (up to 1.80 m physical width and down to 1.30 length/width ratio).
- Added a medial-path fallback for components where the boundary/perimeter estimate is unreliable. It only accepts a component when the same centreline extractor used by the `.lin` writer can recover a sufficiently long path with bounded width and at least a 2.25 path-to-width ratio.
- The PCA fallback allows slightly wider malformed/double-edge ribbons, while retaining a shape/aspect requirement.

#### Explicitly unchanged

- Runway-marking and runway-polygon/OBJ routing from 0.7.79.
- Gate-arrow and separate-arrowhead detection from 0.7.79.
- GE06 texture-group scoping, GE07 gate-number grouping and aircraft stopping-position handling.
- Bezier fitting, DSF coordinate order, endpoint extension/merging, and line texture cropping/writing.
- Ordinary pavement classification and non-GE06 exports.

#### Validation

Added regression tests for a wide open apron ribbon and a compact multi-contour stencil. ZIP and build-script syntax checks are performed when packaging. Cargo tests and Rust compilation could not be run in this environment because `cargo`/`rustc` are unavailable; run `cargo test` on the target Mac before converting the airport.

### 0.7.90 — MSFS2XP 0.7.90 — Compact runway-glyph guard regression fix (patch note)

This release is based on 0.7.89 and changes only `component_is_broad_glyph_artwork`.

#### Fix

A compact, fully filled rectangular runway marking can have a valid centreline when interpreted as a ribbon. In 0.7.89, the open-ribbon recoverability guard ran first and therefore rejected the generic 4.0 m × 1.5 m runway-glyph regression fixture as linework.

0.7.90 adds a narrowly bounded exception before that guard: a component with at most four triangles, one boundary loop, a filled projected envelope, 0.85–4.05 m length, 1.40–2.80 m width, and 1.25–2.90 aspect ratio remains marking artwork and follows the OBJ fallback.

The existing 4.2 m × 1.35 m wide open apron ribbon remains eligible for `.lin` because it falls outside the compact-glyph bounds. The existing recoverable-centreline fallback and all other GE06 line thresholds are unchanged.

#### Explicitly unchanged

- Runway marking routing and runway polygon/OBJ handling from the 0.7.79 baseline.
- Gate-arrow and separate-arrowhead handling from the 0.7.79 baseline.
- GE06 texture-group scoping, GE07 gate-number grouping and stopping-position objects.
- Bezier fitting, DSF coordinate order, endpoint extension/merging, and line texture cropping/writing.
- All 0.7.89 GE06 line recovery thresholds except the compact-glyph precedence rule above.

#### Validation

The specific geometry bounds were checked against the two existing fixtures: the 4.0 m × 1.5 m generic glyph qualifies for OBJ, while the 4.2 m × 1.35 m apron ribbon does not qualify for the compact-glyph exception. Cargo tests and Rust compilation were not run in this environment.

### 0.7.91 — MSFS2XP 0.7.91 — VHHH BGL ground-marking routing (patch note)

This change uses the actual VHHH BGL model/layer identities rather than treating the ground-marking atlases as one generic source.

#### Source-specific output

- `VHHH_GE04` (red/white line meshes) and `VHHH_GE05` (yellow line mesh): connected ribbon candidates are fitted and written as custom `.lin` features. Non-line symbols and candidates that cannot be safely fitted or cropped are retained as grouped OBJ artwork. Neither source uses the `.pol` fallback.
- `VHHH_GE06` (`vhhh_ge_line`, mixed atlas): remains on the existing GE06 mixed analyser, which separates painted ribbons from arrow/gate-approach and runway artwork.
- `VHHH_GE07` (`vhhh_GE_num`): all visible geometry is OBJ-only. Runway-footprint components are grouped on the runway layer; remaining compact glyph/stencil components are grouped within a bounded local envelope intended to keep one gate identifier in one OBJ. No GE07 geometry is sent to the `.lin` or `.pol` routes.
- Other GE layers retain their normal pavement, road, terminal and lighting handling.

#### Texture lookup

The GE_LINE/GE_NUM filename substitution is used only as a fallback when resolving the atlas image for a UV crop. It does not identify or reclassify a source model.

#### Validation status

Added unit coverage for BGL/GLB source-name classification, dedicated line-ribbon eligibility, and bounded four-glyph grouping. The source was reviewed and packaged, but Rust compilation and tests were not run in this environment because `cargo`/`rustc` are unavailable. Real-airport placement and X-Plane rendering therefore still need verification.

### 0.7.92 — MSFS2XP 0.7.92 — curved GE06 line recovery (patch note)

#### Change

- Adds a narrowly bounded curved-ribbon recognition path to the GE06 painted-line classifier.
- The new path uses the measured ribbon travel length, width, PCA footprint, and the same recoverable medial-path extractor used by `.lin` export.
- It runs after directional-arrow / arrowhead checks but before the broad-glyph guard, so arrow artwork and runway numerals retain their OBJ classification.
- Adds a regression assertion to the constant-width curved-ribbon test.

#### Validation

- Source-level patch only. Cargo/rustc are not installed in the current environment, so compilation and Rust tests could not be run.
- Existing GE06 runway-footprint and gate-arrow context guards are unchanged.

### 0.7.93 — MSFS2XP 0.7.93 — GE06 multi-contour glyph guard (patch note)

#### Fix

The 0.7.92 classifier attempted strong curved-ribbon recovery before the broad-glyph safeguard. A compact hollow or irregular multi-contour runway stencil could therefore be accepted as a line when its derived medial path appeared long enough.

The order is now:

1. Exclude semantic arrow/runway-number artwork and detected arrowheads.
2. Apply the compact/broad multi-contour glyph safeguard.
3. Recover genuinely narrow curved ribbons as `.lin`.
4. Apply the ordinary open-ribbon and fallback line tests.

The broad-glyph predicate now explicitly exempts components that independently pass the strict strong-curved-ribbon test. This allows narrow constant-width curves to remain lines even though their PCA footprint can be broad, while compact hollow stencil artwork remains OBJ artwork.

#### Regression coverage

- `ge06_multicontour_runway_glyph_is_not_sent_to_line_extraction`
- `ge06_broad_compact_multicontour_glyph_remains_an_object`
- `ge06_constant_width_curved_ribbon_is_not_mistaken_for_arrowhead`

The curved-ribbon regression now directly asserts that a true constant-width curve is not classified as broad glyph artwork.

#### Validation limitation

This package was source-reviewed and ZIP-integrity checked. Rust/Cargo are unavailable in the build environment, so no compilation or test execution is claimed.

### 0.7.94 — MSFS2XP 0.7.94 — GE06 multi-contour glyph predicate fix (patch note)

#### Fix

The GE06 broad-glyph predicate previously returned early when a component passed the strong curved-ribbon test. A compact hollow runway stencil could therefore be treated as a line because its inner and outer contours produced a recoverable medial path.

The compact multi-contour artwork test now runs first. It requires:

- at least two boundary loops and at least four triangles;
- a bounded PCA envelope (major dimension 0.85–7.5 m);
- a minor dimension of at least 1.05 m;
- a PCA aspect ratio of 1.0–4.4; and
- a projected fill ratio no greater than 0.90.

Only when that compact hollow-glyph test does not match can the strong curved-ribbon exception classify the component as linework. This directly addresses the two failing hollow-stencil tests while preserving the dedicated curved-ribbon path.

#### Validation status

Source changes and package metadata were checked. Rust/Cargo are unavailable in this environment, so the two reported tests and full test suite could not be executed here.

### 0.7.96 — 0.7.96 — GE06 smooth-curve recovery (patch note)

- Added a GE06-only geometry guard for wider curved ribbons whose global PCA footprint is compact or nearly square.
- The guard uses the same successfully recovered centreline used by the `.lin` writer, checks the travelled path against its PCA footprint, and requires curvature distributed over multiple samples. GE04/GE05 classification is unchanged.
- Smooth curved ribbons are exempted from the compact multi-contour glyph fallback. Hollow angular stencils remain OBJ artwork because their recovered paths contain abrupt corners rather than sustained smooth turns.
- Tightened gate-approach protection: a marking near a stand is no longer treated as an arrow solely because of its location. It must also have arrowhead/flare/profile geometry or a separately connected arrowhead. This prevents ordinary taxiway/apron curves near gates being diverted to OBJ.
- Added regression coverage for a wider closed curved ribbon outside the old 0.65 m limit, ordinary curved/straight lines near gate positions, and split-arrowhead shaft protection.

Cargo tests were not run in the build environment because `cargo` and `rustc` are unavailable. The new Rust tests are included for execution in the user's Rust toolchain.


#### Follow-up correction — orientation-independent glyph envelope

The GE04/GE05 regression test exposed a degenerate-PCA edge case: on an almost circular closed ribbon, the arbitrary PCA axis orientation could produce an `aspect` fractionally below 1.0. The compact multi-contour glyph guard now uses sorted PCA extents (`max(extent) / min(extent)`) so its result does not depend on which near-equal axis the eigensolver labels as major. The smooth-curve bypass remains explicitly enabled only for GE06.

### 0.7.97 — MSFS2XP 0.7.97 — GE06 length-based line routing (patch note)

This update changes only the GE06 mixed-atlas classifier and its regression fixtures.

#### Classification

- GE06 curved ribbons may bypass the compact multi-contour stencil guard when the actual centreline is recoverable and the physical ribbon-length estimate is at least **7.0 m**. Compact hollow-stencil checks now run before this threshold, protecting those glyphs while recovering more long curved linework.
- GE06 directional arrows identified by mesh geometry, mesh name, or material name may be exported as `.lin` when their recoverable ribbon/path length is at least **0.75 m**. A qualifying arrow can remain `.lin` even when it overlaps a runway or lies in a gate approach area; location alone no longer forces a sufficiently long line component into OBJ.
- Explicit runway-number/designator identifiers and compact glyph geometry remain protected. Short components and components without a recoverable centreline remain in the OBJ fallback.
- GE04/GE05 call the shared classifier with GE06 length overrides disabled, so their prior treatment is unchanged.

#### Validation limits

The package ZIP, shell-script syntax, version metadata and source structure were checked. `cargo test` and compilation could not be run because `cargo` and `rustc` are unavailable in this environment. A fresh VHHH conversion and X-Plane inspection are still required.

### 0.7.98 — MSFS2XP 0.7.98 — GE06 split-arrow total-length routing (patch note)

The GE06 gate-direction arrow in this scenery is represented by two geometry islands: a narrow shaft and a separate arrowhead. The previous 0.75 m component threshold examined each island independently, so the pair could not express the actual approximately 5.5 m arrow length reliably.

This revision measures a candidate shaft and adjacent triangular/wedge head together in the shaft's principal-axis frame. The head must be a compact filled wedge whose principal direction aligns with the shaft; it must overlap or nearly touch and extend beyond one shaft endpoint. The combined projected extent must reach 5.5 m. Both pieces then receive the same line-routing decision, including when they are in separate GE06 meshes.

For connected arrow silhouettes, the limit uses principal-axis end-to-end extent rather than the area/perimeter ribbon estimate, which can shorten a flared arrow in the estimate. The ordinary curved-line threshold remains 7 m. Runway-number and compact-stencil safeguards remain in place. GE04/GE05 routing is not changed.

Regression tests cover connected arrows, material-labelled arrows, split shaft/head islands in one mesh, and split shaft/head in separate meshes.

Validation limitation: this environment does not have `cargo` or `rustc`, so Rust compilation and tests were not run. ZIP integrity, manifest/lockfile consistency, build-script syntax, and source checks were run.

### 0.7.99 — MSFS2XP 0.7.99 — GE06 arrows retained and grouped as OBJ (patch note)

GE06 directional arrows are OBJ artwork, not custom lines. The line classifier now rejects both connected arrow silhouettes and split shaft/head components regardless of their measured length.

For a split arrow, the converter validates the head as a compact wedge adjacent to and extending beyond the shaft endpoint, then measures the combined end-to-end extent along the shaft direction. A result near 5.5 m (within a 0.75 m tolerance) identifies the two disconnected islands as one marking and groups them into a single OBJ cluster. The measured length is not used to promote arrows into `.lin`.

Ordinary smooth GE06 painted ribbons retain the 7 m length-based fallback to `.lin`. Runway digits and stencil artwork remain OBJ, and GE04/GE05 classification is unchanged.

Regression coverage now checks that connected and split arrows yield no `.lin` candidates, that shaft and head form one shared OBJ cluster both within one mesh and across separate meshes, and that ordinary long curved ribbons remain linework.

Validation in this environment: ZIP integrity, manifest/version consistency, build-script shell syntax, and static source checks. Rust compilation/tests could not be run because `cargo` and `rustc` are unavailable; an X-Plane scenery load was not performed.

### 0.7.101 — MSFS2XP 0.7.101 — GE06 arrowhead profile sampling fix (patch note)

The GE06 arrow geometry regression came from sampling too coarsely near the terminal end. The previous flare detector stopped at 90% of the projected length and the secondary profile detector stopped at 92%; this missed the 5.5 m arrow's shoulder near 86–90% and the pointed tip near 98%.

Both geometry detectors now share a denser, bidirectional 21-station width profile from 2% through 98% of the component's PCA-axis length. The classifier checks for a narrow remote shaft, a one-ended broad shoulder, and a converging terminal tip. The same test works when the PCA axis is reversed. Constant-width and symmetric curved ribbons do not satisfy the one-ended shoulder-and-tip condition.

Directional arrows remain OBJ artwork irrespective of their length; the approximately 5.5 m measurement remains only a shaft/head grouping clue. Ordinary GE06 curved painted lines retain the 7 m `.lin` fallback. Ordinary GE04/GE05 line and glyph routing is unchanged; directional-arrow recognition is shared so arrows remain OBJ in both paths.

Static validation in this environment only: source structure and version consistency were checked, and the ZIP was integrity-tested. Rust tests/build could not be run because `cargo` and `rustc` are unavailable.


#### Follow-up: silhouette-based arrow profile sampling

The generic-name GE06 arrow tests exposed that width sampling included every triangle edge. In a fan-triangulated concave arrow this counted internal diagonals as part of the silhouette, causing the shaft to appear to flare too early. The longitudinal profile now reconstructs welded boundary edges and measures only the outer silhouette; it falls back to triangle-edge sampling only for components without a usable boundary. Regression assertions check the narrow shaft, terminal flare and pointed tip stations directly, in addition to the OBJ-retention tests.

### 0.7.102 — MSFS2XP 0.7.102 — GE06 arrow-atlas UV routing (patch note)

The two directional arrows visible in the right-hand portion of `VHHH_GE_LINE.PNG.DDS` are now identified by their actual atlas UV islands, rather than by a guessed geometric silhouette. The UV rectangles correspond to the two arrow symbols near the right edge of the 2048×2048 atlas (image rows are converted to glTF V-up coordinates).

Every connected component whose UVs lie wholly inside one of those two arrow islands is excluded from GE06 `.lin` extraction and preserved as OBJ. The two atlas islands are handled separately. Disconnected shaft/head fragments that map to the same arrow island are grouped by physical proximity and bounded combined span (targeting the approximately 5.5 m complete marking), without requiring the arrowhead silhouette detector to succeed.

The atlas-specific decision is applied only on the GE06 path; the GE04/GE05 line classifier remains unchanged. Ordinary lines mapped elsewhere in the atlas remain eligible for `.lin`. Existing geometry-based arrow checks remain as a fallback for other arrows not using these two atlas islands.

Regression coverage checks both atlas regions, a disconnected shaft/head pair, two distinct OBJ clusters, no `.lin` output for the arrows, and an ordinary five-metre ribbon outside the arrow UV regions still being eligible for `.lin`.

Validation: source assertions and package metadata are checked; ZIP integrity is checked after packaging. Rust compile/tests and an X-Plane scenery load cannot be run in this environment because `cargo` and `rustc` are unavailable.

### 0.7.103 — MSFS2XP 0.7.103 — GE06 arrows, line joins, and pavement-only polygons (patch note)

#### GE06 arrows

The prior atlas rectangles started too high in the source image and clipped the lower portions of the two arrow symbols. The new windows are derived from the supplied 2048×2048 `VHHH_GE_LINE` image: the left island covers approximately pixels x=1783–1879 / y=865–1376 (U 0.864–0.925 / V 0.315–0.600); the right island covers x=1904–2037 / y=876–1448 (U 0.928–1.002 / V 0.280–0.600). UV V is bottom-up as stored by the GLB reader. The classifier accepts a triangle-centroid hit when at least 20% of a component's centroids fall in the island, with a small UV margin so gutter vertices do not divert split fragments to `.lin`; a test protects the immediately adjacent gold rail from false promotion.

All components mapped to either arrow island remain OBJ. Separate shaft/head fragments within the same island are grouped by their bounded physical span, using approximately 5.5 m as the grouping clue, not as a line-extraction threshold.

#### Same-material line connectivity and Bezier preservation

Source meshes in a shared texture group are combined only if their material IDs and animation part are identical. The connected-line pass then links close endpoints in that combined material-local mesh using physical gap, width compatibility, tangent direction, and reciprocal unique-nearest matching. UV discontinuities across a repeat/crop seam no longer block a geometric continuation.

A successful join concatenates the already recovered dense centreline paths in endpoint order. It does not merge separate triangle surfaces and then ask the medial-axis sampler to rediscover a path. The resulting single ordered path is passed to the existing Bezier fitter. If the combined path cannot be fitted, the original components are retained separately rather than flattened or discarded.

#### Polygon invariant

The projected `.pol` writer rejects any `FlatMesh` not positively classified as pavement. Production marking paths write non-pavement residuals as draped OBJ objects; GE06 line candidates remain custom `.lin`. N24R and existing gate label object handling are not changed.

#### Verification limits

The source, version metadata, build-script syntax and ZIP archive are checked. Rust tests and compilation have not been run because `cargo` and `rustc` are unavailable in the build environment.

### 0.7.104 — MSFS2XP 0.7.104 — WED Bezier splitting, texture-safe joins, and white markings (patch note)

#### Changes

- Curved projected line paths use exact WED-style Split subdivision (De Casteljau at the midpoint) to add editable intermediate Bezier nodes without changing the represented curve. Long or strongly curved spans are recursively split into shorter sections; straight runs remain compact.
- `.lin` definition identity now includes the declared source texture name, source texture bytes, material name and material index, as well as the rendered atlas crop and physical line scale. DSF path joining still requires a shared `.lin` definition, so unrelated textures/materials cannot connect merely because they render identical crop pixels.
- The pavement classifier explicitly recognizes VHHH white/red and yellow painted-line texture identifiers, along with explicit white taxi/runway line texture names, as marking artwork. Those meshes route through the GE04/GE05 line-and-OBJ path or the generic marking OBJ path rather than pavement polygons.
- Only positively identified pavement reaches the `.pol` writer; projected markings remain `.lin` or OBJ.

#### Regression coverage added/updated

- Exact WED split preserves the original cubic at sampled parameter values.
- Same texture/material reuses a `.lin` definition; a different source texture or material receives a different definition even when the pixel crop is identical.
- DSF lines with different `.lin` definitions cannot join at coincident endpoints.
- Generic library/mesh names backed by `VHHH_LINE_R_W` and `VHHH_LINE_Y` texture names are classified as GE04/GE05, not pavement.
- Large white painted-line textures do not enter pavement polygon classification.

#### Verification note

The ZIP can be integrity-checked and the manifest/build script statically checked. Rust compilation and Cargo tests were not run in this environment because `cargo` and `rustc` are unavailable.

### 0.7.105 — MSFS2XP 0.7.105 — bounded Bezier nodes and VHHH_ROAD OBJ routing (patch note)

- Reduced automatic WED-style Bezier splitting: the curve fitter's error-driven subdivision remains authoritative; an extra exact Split is now applied only to a single exceptionally long fitted cubic (at most one added node per path). Already multi-span curves receive no additional subdivision.
- Classified the `VHHH_ROAD` texture identity (`VHHH_ROAD.dds`, including package-relative paths) as marking artwork before the generic footprint-based pavement fallback. Such marking meshes take the non-pavement residual OBJ route and cannot reach the `.pol` writer.
- Added regression coverage for VHHH_ROAD texture classification, one-time subdivision of an exceptionally long single cubic, and no extra splitting of already segmented paths.

### 0.7.106 — MSFS2XP 0.7.106 — material-safe double-line recovery and exact texture crops (patch note)

- Route GE04/GE05 painted-line groups through a material-preserving combine pass before component analysis. Only meshes in the same texture group, material ID and animation part are combined, recovering markings split across GLB primitives without merging separate material variants.
- Recognise both rails of double-edge markings as separate `.lin` paths. Parallel rails stay separate paths; they share the correct source crop instead of being joined into one centreline.
- Require complete UV-crop compatibility before joining endpoint fragments. Sharing a material image alone is insufficient: components mapped to different atlas cells remain separate so a single-line component cannot inherit a neighbouring double-line crop (or vice versa).
- Resolve the texture from the triangle mesh's actual material `baseColor` first; use the group texture key only as a fallback. Crop the exact UV rectangle with no fixed neighbouring-texel padding. Sub-pixel strips are enlarged by nearest-neighbour edge replication, not by sampling adjacent atlas artwork.
- Preserve the existing GE06 arrow-as-OBJ rules, the 7 m curved-line recovery threshold, low-node Bezier fitting and one-time WED-style split for a very long cubic, VHHH_ROAD OBJ routing, white marking routing, and pavement-only `.pol` output.
- Add regression fixtures for GE04 double rails split across primitives, same-material components mapped to different UV rectangles, exact single-stripe cropping beside a neighbouring stripe, and material-texture precedence.

Validation: static source, manifest, build-script and ZIP checks only. Rust compilation/tests and an X-Plane scenery load were not run because this environment has no Rust toolchain.

### 0.7.107 — MSFS2XP 0.7.107 — circular edge lines and runway blue-light correction (patch note)

#### Circular edge lines

- GE04/GE05 dedicated painted-line texture groups now admit closed circular ribbons when the recovered medial path is closed, smooth around the full loop, long relative to stroke width, and mapped to an elongated line-texture UV region.
- The mixed GE_NUM atlas is not given this exception. Rounded glyphs and angular hollow stencil markings remain artwork.
- GE06's smooth closed-curve exemption uses the recovered path rather than relying solely on the boundary-loop counter, so non-manifold closed ribbons can still reach `.lin` extraction when their centreline is demonstrably smooth.

#### Blue lights on runways

- Lit painted-line validation distinguishes taxi/path geometry from runway geometry. Runways can validate centreline lights, but not blue taxiway-edge code 102.
- Runway records contribute physical centre axes even when the scenery's taxi-path network omits `PathKind::Runway` edges.
- Explicitly blue edge-light strings are discarded when at least 80% of their sampled points lie within the runway rectangle (plus a 2 m shoulder tolerance). Blue taxiway-edge strings outside the runway remain eligible.

#### Regression coverage

- Circular smooth closed ribbons qualify for the dedicated painted-line exception.
- Rectangular hollow stencil glyphs do not qualify.
- Blue painted edge lines are not lit on `PathKind::Runway` paths or actual runway records.
- Explicitly blue strings on runways are dropped; blue strings outside runway footprints remain blue.

Rust compilation/tests were not run because `cargo` and `rustc` are unavailable in the build environment.

### 0.7.108 — MSFS2XP 0.7.108 — circular-line and runway-blue-light follow-up (patch note)

#### GE04/GE05 circular edge lines

- Removed the UV-aspect prerequisite from the dedicated GE04/GE05 smooth-curve admission rule. The source layer itself is dedicated painted linework; requiring a particular atlas crop aspect was rejecting valid circular edges.
- Accept any successfully recovered smooth curved ribbon in these dedicated layers, whether a full loop or a smooth arc split at a mesh seam. The mixed GE_NUM numerical/glyph atlas is not changed.
- Compact angular glyphs remain protected by the source-specific route and the curve's width, length, ribbon aspect and sustained-curvature tests.

#### Blue lights on runways

- The previous filter checked blue apron strings and painted-line light geometry, but did not make a final pass over code-102 taxi-path edge flags.
- Added a final pass over all emitted features before `build_lines` returns, including both the painted/string early-return path and the taxi-path path.
- A feature whose sampled points are at least 80% inside the physical runway footprint plus a 10 m safety margin has only its blue light attribute cleared. Its line marking remains.
- Blue taxiway lights outside the runway footprint are preserved.

#### Regression coverage

- A circular curved ribbon in the dedicated GE04/GE05 source is accepted without requiring elongated UV bounds.
- A final code-102 feature on the runway shoulder loses its light attribute, while an otherwise similar blue taxiway feature outside the runway retains it.

Rust compilation/tests were not executed because this environment has no Rust toolchain.

### 0.7.109 — MSFS2XP 0.7.109 — square-UV circular-line and blue taxiway regression fix (patch note)

#### GE04/GE05 circular painted lines

The previous dedicated-line helper delegated to the generic smooth-ribbon classifier. That classifier includes a ribbon/PCA aspect-ratio requirement (`>= 2.25`), which can reject a circular line when its UV island or projected footprint is square.

The dedicated GE04/GE05 helper now independently checks geometry that is relevant to a painted line: a recoverable centreline, at least eight centreline samples, a valid physical stroke width, at least 1.20 m path length, a path-length-to-width ratio of at least 4, and sustained smooth curvature. This helper remains used only in the dedicated GE04/GE05 source branch; the mixed GE_NUM glyph atlas is not affected.

#### Blue taxiway lights

The final all-source code-102 sanitizer previously expanded the runway rectangle by 10 m beyond its physical half-width. A taxiway row 25 m from the runway centreline could therefore be suppressed for a 30 m-wide runway. The final shoulder margin is now 5 m. Blue lights on the runway and immediate shoulder remain suppressed; nearby taxiway-edge lights farther outside the runway footprint remain blue. The initial explicit-string runway check remains at its existing 2 m margin.

#### Regression coverage

The source retains the two failing tests from 0.7.108: `ge06_wider_smooth_closed_curve_bypasses_compact_multicontour_glyph_guard` includes a square-UV variant, and `blue_light_strings_on_runways_are_dropped_but_taxiway_blue_is_kept` checks both runway suppression and taxiway preservation.

### 0.7.110 — 0.7.110 — Circular painted-line recovery across UV seams (patch note)

The previous square-UV regression exposed a component-topology issue, not an aspect-ratio threshold issue. `marking_mesh_components` intentionally separates triangles when a shared physical edge has discontinuous UV coordinates. In the test fixture, this left one quad (two triangles) per UV component; the smooth-path detector therefore never saw the full circular marking.

This version adds a position-connected component builder used only after GE04/GE05 meshes have been restricted to the same resolved texture group, material ID, and animation part. The dedicated smooth-curve classifier expands a seed UV component to its complete physically connected island, then measures and classifies the recovered centreline.

In the GE04/GE05 conversion path, complete positional components are considered for the dedicated smooth-curve exception. Their triangle membership is recorded so their original UV fragments are not also emitted as separate line fragments or residual OBJ objects. Ordinary line strokes continue to use their UV-connected components and existing texture-crop matching rules. Mixed GE06/GE07 atlases are not passed through the new positional grouping.

The square-UV test now asserts that UV connectivity produces multiple components, position connectivity produces one component, and the dedicated curved-line classifier accepts the complete loop.

The existing blue runway-light changes from 0.7.109 are retained without modification.

### 0.7.113 — 0.7.113 — rollback and paired double-line extraction (patch note)

This build is rebased on 0.7.110. It deliberately omits the experimental GE06 position-connected whole-component UV unwrap introduced in 0.7.111 and the later fast-unwrapping changes in 0.7.112. Those changes were associated with a substantial conversion-time increase and more linework remaining in OBJ fallback.

#### Double-line rule

Two separate painted components qualify as the rails of one double-line marking only when:

- They share the exact texture-group key, material ID, and animation part. They may be separate GLB primitives; pairing across primitives is allowed only within that identical source identity.
- Both have recoverable centreline paths and are independently representable by the existing Bezier fitter.
- Their path lengths and stroke widths are comparable.
- Bidirectional nearest-path samples show a consistent, close offset and aligned local tangents.

Both rails are routed to separate `.lin` features. The writer crops each component's own UV region from its actual source texture, preserving single-rail texture appearance and width/repeat scale. The rails are not merged laterally into one path. End-to-end fragments may still join when their complete UV source crop, material, width and endpoint tangents agree.

The new pairing rule is applied to dedicated GE04/GE05 painted-line layers, GE06, and shared ground-line atlas extraction. GE04/GE05 primitives are combined within their source identity first; GE06/shared-atlas primitives can also pair across mesh indices when their full source identity matches. Shared-atlas pairing explicitly excludes runway numbers, directional-arrow profiles, arrowhead fragments, and compact glyph/stencil geometry.

#### Bezier preservation

No new resampling or recursive Bezier subdivision is introduced. Each rail uses the existing bounded, error-driven Bezier fit already present in 0.7.110.

### 0.7.114 — 0.7.114 — Double-line markings as one LIN (patch note)

- A geometrically paired double-line marking is exported as one `.lin` definition and one centreline path, not two parallel `.lin` paths.
- The centreline is sampled midway between both source rails. Curved paths use the existing bounded cubic Bezier fitter; if fitting fails, the same path is exported as a best-effort polyline `.lin`.
- Each rail's exact source UV crop is sampled independently and composed into one cross-track texture: rail A, transparent gap, rail B.
- Pair identity is restricted to the same exact texture group, material index and animation part.
- Both rail components are consumed as a unit after pairing, so neither can appear in the residual OBJ output even if texture or curve quality is imperfect.
- GE04/GE05 and GE06/general atlas line writers now use the same paired-aware writer.
- This is based on the 0.7.113 rollback source; the expensive experimental GE06 position-connectivity/UV-unwrapping work from 0.7.111/0.7.112 is not reintroduced.


Superseded by 0.7.115: double rails are now represented by exactly one line feature/path as well as one shared `.lin` definition; the two source rails are combined into one two-stripe line texture. The 0.7.114 intermediate implementation could emit multiple feature paths when the Bezier fitter split a centreline.

### 0.7.115 — 0.7.115 — one `.lin` path for each double-line marking (patch note)

- A detected double-line pair now becomes exactly one `ProjectedLineFeature`, one centreline path, one `.lin` definition, and one texture containing both painted rails.
- The two source rail UV crops are preserved individually and composed across the line width, with transparent spacing equal to the measured gap.
- Fitted Bezier span groups are collapsed into one path. Existing control handles are retained; any connector introduced between separated span groups is straight and belongs to the same feature.
- If Bezier fitting fails, emit one polyline `.lin`. If source texture extraction fails, use the surviving rail crop or a generated two-stripe fallback texture.
- The paired triangles are consumed together before residual OBJ export. A recognised double-line marking never falls back to OBJ.
- Texture group, material index and animation part must still match exactly. Single-line classification and texture selection are unchanged.
- The source is based on the 0.7.113 rollback and does not include the experimental 0.7.111/0.7.112 UV-unwrapping performance changes.

Validation: source changes and static checks only. Rust compilation/tests are not run when the Rust toolchain is unavailable.

### 0.7.116 — 0.7.116 — curved double-rail pairing fix (patch note)

The 0.7.115 regression test `double_curved_rails_across_primitives_keep_bezier_paths_and_one_texture_identity` exposed an overly strict minimum-separation check. For two translated quarter-circle rails, the nearest-path distance dips briefly near the open end because the translation has a tangent component there. The mean separation, spread, maximum separation, and tangent alignment nevertheless identify a valid paired marking.

The minimum instantaneous separation requirement is now 15% (previously 55%) of the expected distinct-rail gap. The other checks remain unchanged. Pairing still requires the exact texture group, material index, and animation part.

A successful pair is still written as one `.lin` feature with one combined texture containing both painted rails. Both source components are consumed before residual OBJ export. The existing curved fixture remains the regression test for cross-primitive pairing and Bezier retention.

Validation performed in this environment: source predicate and version consistency checks, build-script syntax check, and ZIP integrity check. Rust compilation/tests were not run because `cargo` and `rustc` are unavailable.

### 0.7.117 — MSFS2XP 0.7.117 — GE06 annular line routing and runtime correction (patch note)

#### Why the circle was missed

The supplied `VHHH_GE06_pmm3_atlas_objects_01141.obj` has 108 vertices and 104 triangles. It is one UV-connected component with two closed physical boundary loops. Their radii are approximately 21.764 m and 22.964 m, giving a 1.200 m ribbon. Its UVs span U 0.00231–0.06439 and V −1.67969–2.66797. The V range is repeated texture distance (4.34766 tiles along each semicircle), not the height of one crop and not two separate UV islands.

The old detector expected two UV islands with a small V span. It therefore rejected the actual component before the `.lin` writer could handle it. A generic PCA-derived centreline is also unsuitable for a circle because there is no unique principal axis.

#### Change

The GE06 analyzer now tests each existing UV-connected component directly for exactly two concentric physical boundary loops. It then stores a 64-sample radial midline and physical stroke width. The `.lin` writer crops one exact U strip and one V tile, containing both painted rails, and sets its repeat distance to circumference / (2 × V repeat count), approximately 16.16 m. The entire source component is consumed before OBJ residual generation.

The Bezier fitter receives the precomputed closed midline with 0.12 m fitting tolerance. The 64 radial samples are internal fitting data, not emitted as 64 ordinary line vertices.

#### Runtime

The previous GE06 annular pass built a second position-only connectivity graph for all triangles in every mesh and scanned every UV island for each geometric component. For this source, that work was unnecessary: the UV graph already forms one component. The new path avoids the duplicate full-mesh connectivity pass and looks up only the matching UV component. Arrowhead candidates also use a spatial grid rather than a full candidate scan per component. The experimental per-triangle/per-pixel atlas unwrapping from 0.7.111/0.7.112 remains reverted.

#### Verification status

Static source checks and archive integrity are checked when the release package is built. Rust tests and compilation require a Rust toolchain; this environment does not have `cargo` or `rustc`, so those checks cannot be claimed here.

### 0.7.118 — MSFS2XP 0.7.118 — compile hotfix for annular GE06 texture crop (patch note)

- Fixed `E0277` / `E0599` in `crop_annular_line_texture`: pass the existing `&RgbaImage` directly to `image::imageops::crop_imm` instead of taking an extra reference (`&&RgbaImage`).
- Removed the unused `mesh_index` binding in the connected line-path merge block.
- No classification, texture, geometry, Bezier, or routing behaviour changed from 0.7.117.

### 0.7.119 — MSFS2XP 0.7.119 — WED runway identifiers, pavement headings and close line joins (patch note)

#### WED taxi-route runway identifiers

Runway taxi-route edges now write runway pair names in WED's canonical low-numbered-end-first order. Examples:

- `25C/07C` becomes `07C/25C`
- `25L/07R` becomes `07R/25L`
- `25R/07L` becomes `07L/25R`

This addresses WED's repeated `Runway name ... is illegal` warnings during apt.dat import. Taxi-route endpoint IDs and runway active-zone end names are unchanged.

#### Pavement texture heading

Apron `uv_rotation` (clockwise compass radians from the MSFS source record) is now converted to normalized degrees true for apt.dat pavement heading. Aprons with different texture headings are kept in separate union groups so polygon union cannot erase their independent texture orientation. Synthetic taxiway hard-surface shapes retain heading 0 because they have no source apron material rotation.

#### Close line joins

Close painted-line endpoints can now join at up to 0.75 m, bounded by 2.5 times the larger stroke width. The join still requires the same combined source mesh identity (exact texture key, material and animation part), compatible UV cross-band and crop, compatible widths, reciprocal unique-nearest endpoints, and compatible tangents. The Bezier fitter receives the ordered original centreline samples; it does not flatten the curve.

#### Verification

Added regression tests for canonical WED runway pair names, apron heading propagation and grouping by heading, and a close same-texture curved seam which must become one Bezier line. Rust compilation/tests were not run in this environment because `cargo` and `rustc` are unavailable.

### 0.7.120 — MSFS2XP 0.7.120 — Pavement headings and UV-safe line joins (patch note)

#### Pavement texture headings

- Use the MSFS apron `uv_rotation` field directly as its clockwise compass heading when it is explicitly non-zero; do not add an unconditional 90-degree offset.
- When the field is zero (the common default in exported aprons), infer a stable heading from the apron outline's principal axis when the outline is sufficiently elongated. Compact or near-square aprons retain 0 degrees because they do not have a reliable major axis.
- Generated taxiway pavement rectangles are grouped by their actual segment bearing in 5-degree bins, instead of assigning every generated surface a zero heading. Junction discs remain un-oriented.
- Added regression coverage for explicitly rotated aprons, zero-rotation elongated aprons, and east/west taxiway pavement rows.

#### Connected line components

- Removed the along-stroke UV-overlap requirement from line joining. Adjacent sections of one repeating atlas stripe commonly use translated along-stroke UV ranges and must still connect.
- Retained exact source texture/material/animation-part identity via the existing combined texture-group mesh buckets, matching cross-stroke UV bands, and matching along-stroke UV direction. This keeps single-line and double-line texture bands distinct.
- Merged geometry bounds and ordered Bezier centreline samples, but retain one canonical original UV crop from the first component. Do not union UV bounds across adjacent atlas sections, which can select neighbouring artwork.
- Added a regression fixture with two physically adjacent pieces that use disjoint along-stroke UV ranges but the same cross-stroke texture band; it must produce one connected path and keep the first crop.

#### Verification

- Regression tests were added/updated in `convert/pavement.rs` and `objects.rs`.
- This environment does not have `cargo` or `rustc`, so the Rust tests and compilation could not be run here. Package integrity and static checks were performed separately.

### 0.7.121 — MSFS2XP 0.7.121 — pavement compile hotfix (patch note)

- Fix `E0308` in `apron_texture_heading`: the PCA expression is calculated as `f64` and is now explicitly cast to the function's `f32` return type.
- Fix four `TaxiNode` initializers in pavement unit tests by filling the newly added `kind` and `reverse` fields with the model's `Default` values.
- No production behavior or pavement-heading/line-joining algorithms were changed.

### 0.7.122 — MSFS2XP 0.7.122 — crop-safe curved line seam joins (patch note)

#### Fixes

- Treat the PCA major axis as an unoriented axis when comparing line UVs. Its sign can reverse between adjacent fragments of one smooth curve, so it must not block a physically valid seam/Bezier join.
- Retain the cross-stroke UV band check so single- and double-line artwork remain distinct.
- Allow along-stroke UV ranges to be translated only by an integral number of the same repeated crop period. Arbitrary offsets are rejected, preventing equal-material ribbons that sample different atlas crops from being merged.
- Keep the original first-component UV crop on a successful join; UV bounds are not unioned across atlas cells.

#### Regression coverage

- Different atlas crops with the same material and cross-stroke band remain separate when their along-UV offset is not a repeat-period translation.
- Same-texture fragments with a valid repeated-crop translation still join.
- Curved fragments whose PCA axes have opposite signs can join across a moderate physical seam and retain their Bezier centreline.

#### Validation

- Source-level checks and archive integrity can be performed here.
- `cargo` and `rustc` are not installed in this environment, so Rust compilation and Cargo tests could not be executed. Run the three reported regressions and the full library test suite with the project's Rust 1.88+ toolchain.

### 0.7.123 — MSFS2XP 0.7.123 — close annular LIN seams and verify VHHH pavement headings (patch note)

#### GE06 circular line

- Fix the remaining gap in recognised annular GE06 markings. The radial centreline is now converted from the fitter's open-end WED representation into a cyclic Bezier chain, and the final DSF line-range uses the closed parameter (`1`).
- Remove the repeated closing anchor from the closed DSF chain. Preserve an asymmetric Bezier seam with the same three-record split-node form used for interior joins; use one cyclic node when the incoming/outgoing handles mirror within the 5 mm tolerance.
- If the Bezier fit cannot be safely converted, emit the sampled ring as a closed polyline with its final duplicate anchor removed. The recognised annulus remains one `.lin` and does not fall back to OBJ.
- Add regressions for cyclic Bezier seam conversion and for DSF serialization of a closed four-plane Bezier line with no repeated end anchor.

#### VHHH pavement headings

- Inspect the user's `VHHH.bgl` directly. It contains ten `0xD0` apron records; all ten store an explicit BGL `uv_rotation` of exactly zero. Their triangulated outlines are valid and retain clear geometric principal axes.
- The ten outline-derived headings are approximately `79.64°, 65.23°, 72.28°, 161.74°, 168.03°, 109.49°, 156.25°, 160.65°, 160.81° and 96.08°`. The minimum principal-axis variance ratio is about `1.59`, so none of these records should be treated as square/ambiguous by the 1.20 threshold.
- Preserve the existing geometry-based fallback for zero source rotation, add coverage for all ten measured heading/axis-ratio pairs, and log the inferred heading plus outline vertex count for each zero-rotation apron. This makes it possible to confirm from the next conversion log whether the new build is being used and whether the parser retained the outline.

#### Validation

- Source-level checks and ZIP integrity were checked.
- Rust compilation and Cargo tests could not be run in this environment because `cargo`, `rustc` and `rustfmt` are unavailable. Run the new annular/DSF/pavement regressions and the full test suite with the project's Rust 1.88+ toolchain.

### 0.7.124 — 0.7.124 — shared apron headings and polygonal taxiway joins (patch note)

#### Apron texture heading

- A zero source rotation on a drawn MSFS apron is resolved once from the complete raw BGL outline, before any split/clipping, and stored as an effective rotation. The stored value drives both apt.dat pavement heading and ground `.pol` texture UV orientation.
- Explicit non-zero BGL material rotations are retained. For already-split neutral-model pieces that still have zero rotation, the shared heading helper uses the parent's `tiling_frame` axis, falling back to the piece outline when the frame is degenerate or almost square.
- The pavement grouping key continues to include the inferred heading, so differently oriented textures are not merged into one apt.dat row.
- Regression coverage checks the D0 parser, a split apron with a useful parent frame, all ten VHHH-style apron axes, final apt.dat serialization, and ground decal UVs.

#### Unnecessary circles

- Straight two-segment taxiway continuations no longer receive a join patch.
- Two-way bends use a miter triangle. Multi-way nodes use a flat-sided convex-hull patch built from the arms' cross-sections; there are no round taxiway junction patches.
- Synthetic parking-position discs are removed. A parking radius is aircraft-size metadata, not evidence of a source pavement outline; genuine taxiway lead-in quads and source apron geometry remain.
- GE06 closed-line extraction is restricted to the verified pmm3 annulus with its 104-triangle topology and exact UV signature. Generic closed ribbons remain OBJ artwork.

#### Verification

- Archive integrity and static source/version checks were performed.
- Rust compilation and tests could not be run because `cargo`, `rustc`, and `rustfmt` are unavailable in this environment.

### 0.7.125 — 0.7.125 — compile fix for the zero-rotation apron regression test (patch note)

- Added the explicit `Vec<(f64, f64)>` type to the generated apron test vertices in `src/model/from_bgl.rs`.
- This resolves Rust E0282 at the collection expression: the later `vertices.clone()` and struct literals did not provide enough type information to infer the collection type.
- No production conversion logic, pavement heading calculation, line extraction, or circle filtering was changed.

The listed `dead_code` messages are compiler warnings, not errors. Several refer to legacy/test-only helpers; this patch intentionally leaves them untouched to avoid changing unrelated marking classification code.

### 0.7.126 — 0.7.126 — mutable airport binding in apron heading regression test (patch note)

#### Fix

Changed the `airport` binding in `material_backed_zero_rotation_apron_stores_one_inferred_heading` to `let mut airport` because the test assigns `airport.aprons[0].decal_texture` before invoking `airport_ground`.

This resolves Rust error E0596 in the library test build. No production conversion logic, apron heading calculation, decal UV generation, or object/line classification was changed.

#### Verification

- Confirmed the binding is mutable at the reported test location.
- Confirmed Cargo.toml and Cargo.lock package versions are 0.7.126.
- ZIP integrity checked.
- Rust compilation/tests were not run because `cargo` and `rustc` are unavailable in this environment.

### 0.7.127 — 0.7.127 — accept a four-sided T-junction hull (patch note)

#### Change

- Corrected `multiway_taxiway_junction_uses_a_polygonal_hull_not_a_circle`.
- The fixture forms a T-junction: two collinear through-arms plus one perpendicular branch.
- The convex hull of those three arm cross-sections is legitimately a four-vertex diamond. The previous `ring.len() >= 5` assertion incorrectly rejected that valid polygon and reported `[4, 4, 4, 4]`.
- The regression now identifies the extra join by its compact area and centroid at the shared node, accepts flat-sided hulls with 4–15 vertices, and still rejects the old 16-sided circular disc.
- No production pavement-generation logic was changed; the existing `branch_join_hull` already generates the required four-sided patch for this T-junction.

#### Verification

- Source diff and archive contents checked.
- Rust compilation and tests were not run because `cargo` and `rustc` are unavailable in this environment.

### 0.7.128 — 0.7.128 — Remove redundant taxiway junction squares; force MSFS record identity (patch note)

- Removed the standalone convex-hull patch from multiway taxiway nodes. Segment quads already meet at the shared endpoint; the extra hull was a redundant four-sided square/diamond in WED.
- Kept the triangular miter wedge for genuine two-segment bends. Straight continuations still receive no join polygon.
- Updated the multiway regression to require only the three source arm quads and reject a separate centre patch.
- Treat airport record IDs 0x56 and 0x113 as authoritative MSFS 2020/2024 identities, even when an external hint suggests an older variant. The parser now also probes the MSFS head offsets for those records, so an FSX hint cannot make it start parsing in the middle of an MSFS header and silently lose all apron subrecords.
- Changed the pavement diagnostic to identify the final apt.dat row 110 texture-heading value consumed by WED.

Rust compilation and tests were not run in this environment (cargo/rustc unavailable).

### 0.7.130 — MSFS2XP 0.7.130 — restore pavement classification; keep transparent curves as OBJ (release note)

This release deliberately starts from the 0.7.128 source tree, reverting the 0.7.129 changes that required every projected-mesh component to pass a broad filled-surface test and that restricted taxiway pavement generation to explicitly drawn wide Taxi links. Those changes caused genuine apron/taxiway pavement to fall through to OBJ and suppressed source pavement records.

The 0.7.128 pavement classification and taxiway pavement generation are restored.

The focused new change is in projected painted-line extraction: components whose source material uses alpha blending or a base-colour alpha below 0.999 are not eligible for custom `.lin` extraction. They remain in the textured OBJ residual path, preserving their source transparency and curved geometry. Opaque painted ribbons retain the existing line classifier and Bezier extraction behaviour.

The existing WED row-110 floating-point heading serialization and prior apron heading inference from 0.7.128 are retained. No heading rounding or new pavement geometry filters are introduced.

Rust compilation/tests were not run in this environment; the archive is source-only.

### 0.7.131 — MSFS2XP 0.7.131 — GE06 opaque-line fixtures and transparency regression coverage (release note)

The GE06 path-length/runway-crossing and wide-open-apron-ribbon regression fixtures now include the default opaque material that the GLB loader assigns to primitives without an explicit material. This makes the tests exercise the real loader invariant instead of constructing a model whose mesh material index is invalid. The line classification itself is unchanged: both recoverable opaque ribbons remain eligible for `.lin` output.

Added a focused GE06 regression test confirming that opaque ribbons are eligible for `.lin`, while `AlphaMode::Blend` and partial base-colour alpha remain on the textured OBJ path so the original transparency is preserved.

The 0.7.130 pavement restoration, transparent-curve safeguard, and floating-point WED heading handling are retained.

Rust compilation/tests were not run in this environment because the Rust toolchain (`cargo`/`rustc`) is unavailable.

### 0.7.132 — MSFS2XP 0.7.132 — recognise the VHHH_GE_LINE texture-only source identity (release note)

The shared-ground-atlas router now treats the exact `VHHH_GE_LINE.dds` texture identity as the VHHH GE06 painted-line source even when the BGL library, mesh and material names are generic and only the material's texture path retains that name. This closes a routing gap where the atlas was identified as shared ground artwork but was sent through the generic mixed-atlas classifier rather than the GE06 curve-line analyser.

The recognition remains scoped to the matching texture group inside multi-material models. Sibling asphalt/concrete groups remain on the pavement path. `VHHH_GE_NUM.PNG.DDS` alone remains ambiguous and is not promoted to GE06, preserving GE07 number-artwork handling. The existing GE06 analyser still keeps arrows/runway glyphs as OBJ, emits supported opaque ribbons as `.lin`, and retains blended or partially transparent ribbons as textured OBJ geometry.

The WED `Texture Heading = 0.0` visible on the supplied `projected_mesh...` Draped Orthophoto is not an apt.dat pavement heading. That resource uses explicit per-vertex UV coordinates, so the texture orientation is already encoded in the vertices and the WED heading field is not used. No artificial non-zero heading is written for that orthophoto.

Rust compilation/tests were not run in this environment because `cargo`/`rustc` are unavailable.

### 0.7.133 — MSFS2XP 0.7.133 — keep near-straight broken markings linear (release note)

GE06 and shared-atlas centreline samples can contain several centimetres of lateral variation from triangulation, end-cap sampling, and dash-seam recovery. The previous 2.5 cm straightness cutoff treated that source-mesh noise as a real bend and generated unnecessary WED Bezier control handles on white broken straight markings.

The Bezier fitter now applies a small, width-aware straightness deadband (4–7.5 cm) before and after its limited centreline conditioning. Paths inside that band are written as ordinary two-point straight LIN paths. Clearly curved ribbons continue through the existing bounded cubic-Bezier fitter. The change does not alter source line classification, UV crop matching, or texture-group selection.

Added a regression fixture with realistic centimetre-scale lateral jitter that must remain linear; existing quarter-circle and curved-ribbon fixtures continue to require Bezier handles.

Rust compilation/tests were not run in this environment because cargo/rustc are unavailable. ZIP integrity and source/version consistency checks were performed.

### 0.7.134 — MSFS2XP 0.7.134 — recover remaining GE06 curves and suppress micro-lines (release note)

This update is based on 0.7.133 and preserves its straightness deadband for broken markings, the 0.7.132 texture-only `VHHH_GE_LINE.dds` source routing, and the 0.7.128 pavement baseline.

#### GE06 curve routing

- Added a GE06-specific predicate for smooth open ribbons. It uses a recoverable centreline, a minimum physical path length, a minimum path-to-width ratio, and sustained gradual turning rather than relying only on the stricter dedicated-layer GE04/GE05 curve thresholds.
- Applied that predicate both to individual UV islands and to physically connected geometry split across UV seams. Seam recovery still requires matching atlas crop identity, opaque material, open-ribbon topology, and the existing arrow/glyph/runway protections.
- Detached arrowheads and gate-approach arrow artwork remain OBJ objects; runway numbers, directional arrows, compact glyphs, and transparent/blended source markings are not promoted to LIN.

#### Short LIN output

- Keeps the existing 0.25 m minimum for standalone GE06 components after endpoint joining; the 0.28 m short-dash regression fixture is deliberately retained.
- Applies the same minimum to GE06 subpaths emitted after Bezier-path combination, so short fragments created by a split-handle join are not written as separate `.lin` features.

#### Verification

- Added a regression test for a shorter, wider 90-degree open GE06 curve that should still become a LIN feature.
- Retained the UV-seam curve-recovery and tiny-fragment/real-short-dash regression tests from the development source tree.
- ZIP integrity is checked, but Rust compilation and tests were not run in this environment because `cargo` and `rustc` are unavailable.

### 0.7.135 — MSFS2XP 0.7.135 (release note)

- Expanded GE06 curve recovery to include the existing smooth-curved-ribbon geometry test in both direct UV-island classification and position-connected UV-seam recovery. Existing arrow, runway glyph, broad-glyph, and opaque-material guards remain in place.
- Raised the minimum standalone GE06 path length to 0.40 m. Isolated 0.12 m and 0.28 m fragments are now suppressed; longer genuine markings remain eligible.
- Crucially, filter fitted subpaths before writing their content-addressed `msfs_atlas_line_*.lin` and PNG resources. This prevents a component whose fitted pieces are all too short from creating an orphan LIN resource.

### 0.7.136 — MSFS2XP 0.7.136 — GE06 measured-polyline fallback (release note)

The supplied VHHH debug log showed 27 GE06 line candidates (each reported as 110 source triangles) recognised as linework but returned to OBJ because the cubic Bezier fitter exceeded its 12-span/error budget. In addition, the GE04 source had 77 separate fit failures; those are not changed by this GE06-specific fix.

This release keeps the GE06 candidate on the custom `.lin` path when its cubic fit fails: it simplifies the already recovered centreline using an iterative Ramer–Douglas–Peucker pass at a width-scaled 1–4 cm tolerance and emits a polyline LIN. The candidate still needs a valid atlas crop; missing/uncroppable source texture retains the pre-existing fallback behavior. Other projected-line sources retain their original OBJ-on-fit-failure behavior.

The short-path prefilter remains before LIN/PNG asset creation, so rejected short fragments should not create new orphaned line definitions. This does not delete stale files left in an existing output package; remove the previous output package before validating.

Added a regression test that checks a compound measured curve survives simplification with a bounded geometric error. Rust tests were not run in this environment because Cargo/rustc are unavailable.

### 0.7.137 — Release notes — 0.7.137 (release note)

#### GE06 short-dash candidate regression

- Retain measurable short GE06 edge/dash fragments in the line analyser so disconnected 0.28 m candidates are not discarded before downstream processing.
- Keep the 0.40 m standalone LIN output threshold in the writer, before any hashed `.lin` or PNG asset is created. The short fragments can therefore be inspected/joined, but isolated sub-threshold paths do not create standalone line resources.
- Keep the existing GE06 curve polyline fallback and arrow/runway/gate OBJ protections unchanged.
- Update regression coverage to distinguish line-candidate analysis from final LIN asset emission.

The Rust test suite was not run when this source package was prepared; run `cargo test --lib` with the Rust toolchain installed.

### 0.7.138 — MSFS2XP 0.7.138 — GE06 tiny-fragment analyser threshold (release note)

- Rejects isolated GE06 seam-noise fragments shorter than 0.16 m after line-component merging.
- Keeps 0.28 m broken-line dash candidates available for downstream output and endpoint joining.
- Leaves the 0.40 m minimum for final standalone LIN/PNG asset creation unchanged.
- Applies the tiny-fragment check after merging, so small pieces that join into a valid line are not discarded prematurely.
- No changes to arrow, runway marking, gate marking, or transparent-material protection.

ZIP integrity was checked. Rust tests were not run because Cargo/rustc are unavailable in this environment.

### 0.7.139 — MSFS2XP 0.7.139 (release note)

#### GE06 compound-curve recovery

- GE06 line candidates now receive a bounded 32-span cubic-Bezier fitting budget instead of the ordinary 12-span budget. This is intended for long compound apron curves that otherwise fall back to dense measured polylines or remain OBJ artwork.
- GE04/GE05 and other ordinary marking sources retain the existing 12-span fitter budget.
- The measured-polyline fallback remains in place for GE06 candidates that cannot be represented within the larger cubic budget. Its successful fallback is logged at INFO rather than WARN so it is not misreported as a failed conversion.

#### Selectable GUI logs

- macOS Convert, Validate and Inspect log panels are now read-only selectable text instead of non-interactive text boxes.
- Added a **Copy all log** button to each panel. Individual lines or ranges can also be dragged over and copied with Command-C.

#### Verification

- Source ZIP integrity checked after packaging.
- Rust compilation and tests were not run in this environment because the Rust toolchain is unavailable.

### 0.7.140 — MSFS2XP 0.7.140 — GE06 measured Bezier fallback and bay-handle correction (release note)

- Replace the GE06 61-node measured-polyline fallback with a measured, piecewise-cubic Bezier spline when the error-driven 32-span fitter cannot converge. The fallback retains the recovered centreline anchors and derives local Catmull-Rom-style tangents, so GE06 curves remain editable Bezier features instead of long sequences of straight edges.
- Bound spline handles to one third of each local chord. Near-reversal corners keep zero-length handles rather than making loops.
- Stabilise the primary cubic least-squares solve with a scale-relative determinant check, shorten endpoint tangent sampling windows, and cap solved handles relative to the local chord. This prevents handles from extending far beyond short lead-in sections and pulling curves away from bay entrances.
- Convert physical line-width-based fitting tolerance into mesh-local units before fitting, matching the later mesh-to-geographic transform.
- Keep the 61-node polyline only as an explicitly logged emergency fallback for degenerate geometry that cannot produce a safe cubic spline.
- Preserve GE06 arrow/runway/glyph OBJ routing, transparent-material protection, short-fragment filters, and the 0.7.139 selectable/copyable macOS GUI logs.

Regression coverage: compound GE06 paths produce actual Bezier handles after the normal fit budget is exhausted; bay lead-in spline controls remain bounded by their local chords. Existing arrow OBJ tests remain unchanged.

Build note: the source ZIP is integrity-checked. Rust compilation/tests were not run in this environment because `cargo` and `rustc` are unavailable.

### 0.7.141 — MSFS2XP 0.7.141 — curved line endpoint placement (release note)

#### Investigation

The 0.7.140 GE06 Bezier fallback preserves the measured first and last centreline anchors. Its new tangent-window and handle-length changes affect curve handles, not anchor coordinates. The geographic longitude/latitude conversion from 0.7.67 and the local downstream seam-snap fix from 0.7.68 are still present.

The likely source of misplaced terminals was older centreline recovery:

- Open-boundary extraction selected end-cap pairs based mainly on local turn and edge length. At triangulated bends, short boundary edges could be mistaken for real caps, placing the averaged centreline endpoint at the wrong cross-section.
- The PCA fallback extrapolated an endpoint along its local tangent to a global principal-axis plane with only a 0.55 alignment requirement. On a curved terminal section, that intersection can be laterally displaced from the actual cap centre.

#### Changes

- Validate that the two paired ribbon sides travel in consistent directions at both ends.
- Require the selected cap edges to have compatible cross-track directions.
- Apply PCA end-cap extrapolation only when the endpoint is locally straight and its tangent is closely aligned with the PCA axis. Curved/off-axis endpoints retain their measured centreline position.
- Keep straight, axis-aligned end-cap extension, Bezier coordinate conversion, DSF seam merging, and GE06 measured-Bezier fallback intact.

#### Validation

Added a unit test for straight versus curved/off-axis endpoint extrapolation. ZIP integrity can be checked locally; Rust compilation and the full test suite were not run because Cargo and rustc are not installed in the current environment.

### 0.7.142 — Release notes — 0.7.142 (patch note)

#### Compile hotfix for curved endpoint placement

- Fixed the `f32`/`f64` mismatch in `marking_endpoint_is_axis_aligned`. The local outgoing tangent is explicitly promoted to `f64` for its dot product with the PCA principal axis, keeping the PCA frame precision and the existing 0.97 straightness / 0.90 axis-alignment thresholds unchanged.
- No endpoint-placement thresholds, curve fitting, joining, or OBJ/LIN classification behaviour was otherwise changed.

Validation: source and lockfile version numbers were updated and ZIP integrity was checked. Rust compilation/tests were not run because `cargo` and `rustc` are not installed in this environment.

### 0.7.142 — Release notes — 0.7.142 (release note)

#### Compile hotfix for curved endpoint placement

- Fixed the `f32`/`f64` mismatch in `marking_endpoint_is_axis_aligned`. The local outgoing tangent is explicitly promoted to `f64` for its dot product with the PCA principal axis, keeping the PCA frame precision and the existing 0.97 straightness / 0.90 axis-alignment thresholds unchanged.
- No endpoint-placement thresholds, curve fitting, joining, or OBJ/LIN classification behaviour was otherwise changed.

Validation: source and lockfile version numbers were updated and ZIP integrity was checked. Rust compilation/tests were not run because `cargo` and `rustc` are not installed in this environment.

### 0.7.143 — MSFS2XP 0.7.143 (release note)

#### GE06 curve-seam and endpoint guard regression fix

- Restored moderate-gap same-texture curve joining for curved ribbons. The global
  parallel-cap test was invalid for curved markings: the cross-track direction
  rotates naturally between the two caps, so it rejected legitimate arc fragments.
  Local side-chain direction checks remain in place to validate the paired caps.
- Tightened the PCA end-cap extrapolation straightness threshold from 0.97 to 0.995.
  A visibly bent terminal segment now retains its measured endpoint rather than
  being projected onto a global PCA plane.
- Preserved coordinate ordering, Bezier fitting, line classification, and OBJ arrow
  protections.

The regression tests supplied for `close_same_texture_curve_seam_allows_moderate_gap_and_bezier_join`
and `pca_endcap_extension_is_limited_to_straight_axis_aligned_ends` cover both changes.

### 0.7.144 — MSFS2XP 0.7.144 (release note)

#### Taxiway-to-bay lead-in endpoint preservation

- Require connected line fragments to have opposing outward endpoint tangents before joining. A perpendicular or divergent branch at a taxiway junction is not treated as a continuation seam.
- This prevents a bay lead-in from being merged into the straight taxiway marking when the two share an endpoint, material and UV crop; the lead-in retains its measured endpoint.
- Preserve moderate, continuous curve seams and keep existing crop/material/animation identity checks, arrow OBJ routing, and the 0.7.143 endpoint-extrapolation guard.
- Add a regression test with a perpendicular taxiway/bay-lead-in junction using the same material and UV crop.

Validation: source changes and ZIP integrity checked. Rust compilation/tests were not run because Cargo and rustc are not installed in this environment.

### 0.7.145 — MSFS2XP 0.7.145 (release note)

#### GE06 position-connected curve junction guard

- Fixes a gap in the 0.7.144 endpoint-direction guard: UV-separated source pieces were first joined by the GE06 position-connectivity pass, before `merge_connected_line_components()` could apply its tangent check.
- GE06 UV islands are now combined into one curve only when their physical shared edges form a simple open chain, each seam is a short end cap near both centreline endpoints, and the outward tangents oppose one another. T-junctions, side overlaps and branched contacts are left as separate source components.
- Keeps true curved UV-seam continuations eligible for one Bezier `.lin` path. Arrow/glyph OBJ protections and general line/pavement routing are not intentionally changed.
- Adds regressions for a valid split quarter-circle and a perpendicular side-connected taxiway/bay junction.

Validation: source changes and ZIP integrity checked. Rust compilation/tests were not run because Cargo and rustc are not installed in this environment.

### 0.7.146 — MSFS2XP 0.7.146 (release note)

#### GE06 junction-guard compile hotfix

- Resolve the `f64`/`f32` comparison in the UV-seam length guard by converting the scale and width limit to `f64` for the comparison.
- Restore mutability for the split-arrow test fixture, which appends the detached arrowhead vertices.
- Remove unused `Material` / `Model` imports and unnecessary `mut` in the perpendicular-junction test.
- Preserve the 0.7.145 GE06 position-connected UV-seam junction guard and all production classification logic.

Validation: source changes and ZIP integrity checked. Rust compilation/tests were not run because Cargo and rustc are not installed in this environment.

### 0.7.147 — MSFS2XP 0.7.147 (release note)

#### GE06 unequal-length UV-seam curve recovery

The GE06 seam matcher previously required adjacent UV islands to have almost identical along-stroke UV spans. That rejected continuous lines split into unequal-length primitives even when both UV islands restarted at the same atlas coordinate and used a consistent physical-to-UV mapping.

The matcher now accepts that case only when:

- the cross-stroke UV bands still match;
- both islands restart at the same along-stroke coordinate;
- their measured physical metres-per-UV-unit agree within 25%;
- the existing position-connected seam, short end-cap, and opposing-tangent checks pass.

Unequal UV spans with inconsistent physical scale remain separate. Translated UV ranges still use the previous strict repeat-period rule. Runway numbers, direction arrows, gate-arrow artwork, gate identifiers, stop positions and pavement handling are unchanged.

Validation: added a regression fixture for a 2:1 physical-length / UV-span relationship and a negative fixture for mismatched UV density. ZIP integrity was checked. Rust compilation/tests could not be run because Cargo and rustc are not installed in the environment.

### 0.7.148 — MSFS2XP 0.7.148 — GE06 line continuity and texture-crop selection (patch note)

This update addresses two coupled failure modes in connected GE06 linework:

- UV islands with nearly-overlapping cross-stroke bands could still be joined even when the source geometry widths mapped to materially different atlas widths. The matcher now checks the physical-width-to-UV-band scale in addition to the UV overlap and span, preventing a thinner single-line crop from being used for a wider marking.
- When multiple compatible islands were joined, the output used whichever UV crop happened to be first in triangle/primitive order. The crop is now selected deterministically by the broadest compatible cross-stroke band, then the longest along-stroke sample, with triangle count only as a tie-breaker. This applies both to endpoint-linked line components and to position-connected GE06 curves split at UV seams.

The 0.7.147 unequal-length seam check remains, so adjacent pieces can have different physical lengths when their physical-to-UV scales agree. T-junction tangent protection, runway/gate arrow and glyph OBJ routing, stop-position objects, and pavement handling are unchanged.

Added regression fixtures for same-UV/different-physical-width rejection and order-independent preference for the wider compatible crop. ZIP integrity and source-level checks are performed; Rust compilation/tests are not claimed because Cargo/rustc are unavailable in this environment.

### 0.7.148 — MSFS2XP 0.7.148 — GE06 line width and texture crop (release note)

This update fixes an order-dependent GE06 seam case: a continuous painted line could inherit the UV crop of the first primitive, even when that primitive mapped to a thinner neighbouring atlas strip. Candidate UV islands are now ordered by measured cross-stroke band before the shared crop is selected. Physical ribbon width is compared with UV cross-band scale so distinct line styles are not joined into one texture definition.

The ordinary line merger uses the same deterministic crop rule after a compatible endpoint join. It does not union UV bounds, which could cross into adjacent atlas artwork.

Runway numbers/arrows, gate identifiers, aircraft stop-position markings and pavement routing are not reclassified by this change.

Validation: source changes and ZIP integrity only. Cargo/rustc are unavailable in this environment, so Rust compilation and tests were not run; a fresh VHHH conversion is still required to confirm the visible result.

### 0.7.149 — MSFS2XP 0.7.149 (release note)

GE06 position-connected UV seams now require a true end-cap cross-section on both ribbons, preventing a taxiway side branch from being merged into a curved bay lead-in. Geographic Bezier handles are checked after coordinate conversion; a backwards handle falls back to the full sampled centreline as a straight/polyline `.lin`, so one bad handle cannot make half the painted line disappear. The coordinate transform continues to write longitude and latitude by named fields.

The macOS and Windows GUIs now terminate a conversion/inspection/validation task after ten minutes without any output, rather than remaining busy forever on a stalled image/model operation.

Validation: source changes and ZIP integrity only. Cargo/rustc were unavailable, so Rust tests and compilation were not run.

### 0.7.150 — MSFS2XP 0.7.150 — per-image timeout and GE06 crop compatibility (patch note)

This update keeps UV crop identity separate from physical ribbon width where two components run in different physical directions. A perpendicular taxiway/bay branch is allowed to share the same repeated texture crop, then rejected by the geometric seam-topology check. Parallel thin and wide ribbons still fail the physical-width-to-UV-band scale test. This restores the branch regression fixture without weakening crop protection for parallel line styles.

Each planned source texture image is now converted on an isolated worker with a hard 30-second receive deadline. If one image decoder/conversion does not return by then, that image is recorded as failed and the remaining images continue. The detached worker cannot hold up the Rayon conversion task; it is released when the process exits. Per-image start/completion and timeout errors are logged with the source filename. The existing 10-minute whole-job GUI watchdog remains as a separate fallback for non-image stalls.

Rust compilation and tests were not run because Cargo/rustc are unavailable in this environment. ZIP integrity and source-level checks are performed only.

### 0.7.150 — MSFS2XP 0.7.150 — per-image timeout and GE06 crop compatibility (release note)

This update keeps UV crop identity separate from physical ribbon width where two components run in different physical directions. A perpendicular taxiway/bay branch is allowed to share the same repeated texture crop, then rejected by the geometric seam-topology check. Parallel thin and wide ribbons still fail the physical-width-to-UV-band scale test. This restores the branch regression fixture without weakening crop protection for parallel line styles.

Each planned source texture image is now converted on an isolated worker with a hard 30-second receive deadline. If one image decoder/conversion does not return by then, that image is recorded as failed and the remaining images continue. The detached worker cannot hold up the Rayon conversion task; it is released when the process exits. Per-image start/completion and timeout errors are logged with the source filename. The existing 10-minute whole-job GUI watchdog remains as a separate fallback for non-image stalls.

Rust compilation and tests were not run because Cargo/rustc are unavailable in this environment. ZIP integrity and source-level checks are performed only.

### 0.7.151 — 0.7.151 — KTX2 planning and bounded image workers (patch note)

The 0.7.150 deadline covered final planned-texture conversion, but several earlier paths could still decode a KTX2 synchronously: `output_extension`, `has_alpha_channel`/`decal_output_extension`, `decode_within` in MaterialLib and ground-image scans, decal validation, line-atlas loading, and early painted-line texture conversion. In particular, output naming could invoke the Basis Universal transcoder before any per-image timeout was active.

This update makes KTX2 output-extension and alpha checks header/metadata-only, puts `decode_within` and the early painted-line conversion behind the same 30-second image worker, logs failed painted-line source paths, and puts a finite cap on detached image workers. KTX2 dimensions and aggregate decoded mip payload are also bounded before allocation/transcoding.

WED inspection note: the supplied `earth.wed.xml` vertex at 22.308348883, 113.912068160 belongs to `msfs_atlas_line_11bf2292777d.lin`. Its two handles have the correct directions for the adjacent spans; there is no latitude/longitude swap at this vertex. The line's endpoint at 22.308354138, 113.912127278 is also the endpoint of `msfs_atlas_line_9aab03ff94a5.lin`, a separate line placement with a different texture definition. This is a shared endpoint between distinct line features, not a malformed coordinate.

Validation: source-level review only; Cargo/rustc are unavailable. The ZIP integrity check is required before distribution.

### 0.7.151 — MSFS2XP 0.7.151 — KTX2 no-stall handling (release note)

A conversion could still appear frozen on a KTX2 source because output-extension and alpha planning fully loaded/transcoded Basis KTX2 before the previous per-image conversion timeout was reached. Those planning paths now inspect only the KTX2 header/metadata. Full image decoding and early painted-line conversion run in isolated workers with a 30-second deadline. Timed-out files are logged and skipped; painted lines retain the existing generated-texture fallback. All `decode_within` call sites are covered, including MaterialLib probing, package texture scans, decal validation and line-atlas loading.

KTX2 width/height and total decoded mip payload are bounded to reject corrupt or excessive inputs before allocation. A cap of 16 detached workers prevents repeated stuck codecs from creating unbounded threads. The existing GUI whole-job watchdog remains a separate fallback for non-image stalls.

Validation: source inspection and ZIP integrity only. Cargo/rustc are unavailable here, so Rust compilation and tests have not been run.

### 0.7.152 — 0.7.152 — KTX2 retry prevention and VHHH disappearing-line fix (patch note)

#### KTX2 no-stall handling

- MaterialLib candidate validation now reads and decodes each candidate within one 30-second image deadline.
- Timed-out KTX2 sources are quarantined. Once a KTX2 timeout occurs, subsequent KTX2 transcoding is skipped for this conversion so DDS/PNG siblings and unrelated images can continue.
- Timed-out workers release their caller slot immediately. Detached workers are tracked and bounded; if the safety limit is reached, the affected image is skipped rather than blocking the conversion.

#### WED line at 22.308348883, 113.912068160

- The supplied WED file identifies the line as `msfs_atlas_line_11bf2292777d.lin`.
- Its middle split Bezier node has incoming and outgoing tangent vectors with a cosine of approximately -0.9995: an almost exact 180-degree reversal.
- Such a cusp is downgraded to a non-Bezier `.lin` so the stroke is not lost by the Bezier renderer.
- Coincident split-node records are deduplicated when falling back to a polyline, avoiding zero-length line segments.
- A regression test uses the exact WED anchors and handle offsets.

#### Validation

- ZIP integrity checked after packaging.
- Rust compilation and tests were not run because Cargo/rustc are unavailable in this environment.

### 0.7.152 — MSFS2XP 0.7.152 (release note)

#### KTX2 image stalls

- MaterialLib texture-candidate probing now uses the path-aware 30-second read and decode helpers. A timed-out candidate is quarantined and is not retried on later lookups.
- A timed-out KTX2 disables further KTX2 transcoding for the remainder of the conversion. DDS/PNG siblings and non-KTX2 images continue to be processed.
- Timed-out worker slots are released to the caller immediately. A bounded abandoned-worker count prevents unbounded detached decoder threads; when that safety limit is reached, only the affected image is skipped.

#### GE06 disappearing line at the supplied WED vertex

- Added a geographic split-Bezier cusp check. A near-180-degree incoming/outgoing reversal is downgraded to the same anchor sequence as a non-Bezier `.lin`, avoiding the disappearing half-stroke at `22.308348883, 113.912068160`.
- Added a regression test using the exact three anchors and handles from `msfs_atlas_line_11bf2292777d.lin` in the supplied `earth.wed.xml`.

#### Validation

The source was reviewed and the archive was checked for ZIP integrity. Rust compilation and tests were not run because the environment does not provide Cargo/rustc.

### 0.7.153 — 0.7.153 compile fix (patch note)

`src/objects.rs`: `run_image_operation` returns `Result<T, TextureError>` where `T` is the successful value returned by the closure. The closure returns `Result<(Converted, Option<Night>), TextureError>`, so the worker wrapper consumes that inner result. Therefore the success arm receives `(Converted, Option<Night>)`, and must use `Ok(result)` rather than call `.map_err(...)` on the tuple.

`src/texture/mod.rs`: the KTX2 test loop used unsuffixed integer literals and Rust could not infer the integer type for `to_le_bytes()`. The first literal is now `0u32`, fixing the array element type.

### 0.7.153 — MSFS2XP 0.7.153 (release note)

This is a compile-fix release based on 0.7.152.

- Corrected `convert_source_with_timeout` to return the converted texture tuple from the successful `run_image_operation` branch. The worker wrapper already unwraps the closure's `Result`, so the value in that branch is not itself a `Result`.
- Added an explicit `u32` type to the KTX2 metadata test values before calling `to_le_bytes()`.
- Preserves the 0.7.152 KTX2 timeout/quarantine safeguards and the WED split-Bezier cusp downgrade for the VHHH line vertex at 22.308348883, 113.912068160.

Rust compilation and tests have not been run in this packaging environment.

### 0.7.154 — 0.7.154 image worker queue fix (patch note)

#### Failure

`simobjects::tests::each_skin_draws_its_own_images` failed while opening a texture named by an emitted OBJ. The source texture was planned, but the output file could be absent when its conversion was rejected by the image worker limit.

#### Cause

`run_image_operation_with_timeout` treated `ACTIVE_IMAGE_WORKERS >= MAX_DETACHED_IMAGE_WORKERS` (four) as a terminal `WorkerLimit`. The package texture writer submits planned image conversions in parallel, and Rust tests also run concurrently. Four unrelated active image operations could therefore cause a fifth normal PNG/DDS image to be skipped.

#### Change

- Introduce a condition-variable-backed slot queue.
- Wait for a live worker slot instead of rejecting routine contention.
- Notify waiters when a worker finishes, when worker startup fails, or when the caller's timeout releases the slot.
- Preserve the 30-second timeout for each actual image operation and the eight-abandoned-worker hard safety cap.
- Serialize slot-count changes with the queue mutex so notifications cannot be lost between the availability check and the condition-variable wait.

This change addresses the missing-texture failure mechanism without weakening the per-image timeout or allowing an unlimited number of simultaneously active/abandoned decoder workers.

### 0.7.154 — MSFS2XP 0.7.154 (release note)

This release fixes intermittent missing output textures under parallel conversion.

The image worker pool previously returned `WorkerLimit` as soon as four operations were active. The object writer could still retain a `TEXTURE` line for the planned output, while the image conversion was skipped; the skin-image regression test then failed when it attempted to open that missing output. Calls now wait for a worker slot. Worker completion, a failed thread spawn, and timeout-driven slot release all wake queued work.

The individual image conversion timeout and the maximum abandoned-worker safeguard remain active. A KTX2 timeout still quarantines that source and disables subsequent KTX2 transcoding for the conversion.

Validation in this environment: source inspected and ZIP integrity checked. Rust compilation and tests were not run because Cargo/rustc are unavailable.

### 0.7.155 — Patch notes — 0.7.155 GE06 measured lines and faulty-KTX2 quarantine (patch note)

This patch follows 0.7.154.

1. `src/objects.rs`
   - Route all VHHH GE06 custom lines through their dense measured centreline with no Bezier handles. This covers single ribbons, paired double lines and closed annular markings. Non-GE06 line extraction/fitting is unchanged.
   - This avoids the WED/DSF split-node conversion changing an authored curve around a cusp or branch. The measured reversal at latitude 22.308348883, longitude 113.912068160 stays a polyline vertex.
   - Same-definition LIN merging requires a clear forward continuation (direction dot >= 0.50); right-angle taxiway/bay intersections remain separate.
   - Add regression coverage for the GE06 polyline path and branch protection.

2. `src/xplane/dsf.rs`
   - Same-definition line endpoints are merged only when the local path directions have dot product at least 0.50. Smooth seam continuations still merge; sharp intersections/branches remain separate.
   - Add a right-angle taxiway/bay junction regression.

3. `src/texture/mod.rs`
   - Identify KTX2 by extension or its 12-byte file signature, including misleading suffixes such as `.gltx`.
   - Quarantine malformed/unsupported KTX2 by path without disabling sibling KTX2; a timeout still trips the conversion-wide KTX2 circuit breaker.
   - Add encoded source-size limits before full reads (512 MiB for KTX2, 1 GiB for other source images).
   - Exclude worker-queue wait from the 30-second image-operation deadline, so queued good textures are not marked as timed out.
   - Add a truncated-KTX2 quarantine regression using a misleading file suffix.

4. Worker queue
   - Keep at most four active image operations and eight abandoned workers. A caller waits for an available slot, then receives the full 30-second operation deadline. Timed-out operations wake queued callers.

No Rust build or test run is claimed; Cargo/rustc are unavailable in this environment.

### 0.7.155 — MSFS2XP 0.7.155 (release note)

#### GE06 line placement

VHHH GE06 projected custom lines now use the dense measured mesh centreline as non-Bezier LIN geometry. Cubic handles are disabled for GE06 open lines, paired double lines and annular lines until the full source-to-WED split-handle conversion can be verified against the airport. This prevents a Bezier handle or post-fit endpoint merge from pulling the taxiway-to-bay lead-in into a neighbouring branch. The measured cusp at 22.308348883, 113.912068160 remains an explicit polyline vertex. Other non-GE06 line sources retain their existing curve fitting.

#### Faulty KTX2 handling

- Identify KTX2 by its filename suffix or its 12-byte file signature, including files with misleading extensions such as `.gltx`.
- Quarantine fast malformed/unsupported KTX2 failures by path, avoiding repeated attempts during later material and texture probes.
- Quarantine timed-out KTX2 and trip the conversion-wide KTX2 breaker, while allowing unrelated DDS/PNG images to proceed.
- Enforce encoded source limits before full reads: 512 MiB for KTX2 and 1 GiB for other images.
- Keep the 30-second per-image operation deadline, four active worker slots, and eight-abandoned-worker safety cap. Queue wait is excluded from the per-image deadline, so jobs are not quarantined before a worker starts them.

#### Validation

Added regression coverage for the exact measured cusp, non-Bezier GE06 output, sharp same-definition junctions, and malformed KTX2 recognition/quarantine under a misleading suffix. Rust compilation/tests were not run here because Cargo and rustc are unavailable. ZIP integrity is checked on the release archive.

### 0.7.156 — Patch notes — 0.7.156 Condvar compile hotfix (patch note)

This patch follows 0.7.155.

- In `src/texture/mod.rs`, use the `MutexGuard` returned directly by `Condvar::wait`; do not destructure it as a tuple.
- Remove the unused module-level `Instant` import while retaining `Duration`.
- No runtime policy changes: four active image workers, queue wait excluded from the per-image deadline, 30-second image-operation deadline, and the eight-abandoned-worker safety cap are unchanged.
- Preserve the 0.7.155 GE06 measured non-Bezier line output and KTX2 signature/quarantine changes.

No Rust build or test run is claimed in this environment.

### 0.7.156 — MSFS2XP 0.7.156 (release note)

0.7.156 is a compile hotfix for the 0.7.155 image-worker queue. `Condvar::wait` returns a `MutexGuard` directly, so the queue now assigns that guard directly instead of destructuring it as a `(guard, timeout_result)` tuple. The now-unused module-level `Instant` import is removed; test-local timing imports remain unchanged. No worker-pool policy, timeout, KTX2 quarantine, or GE06 line-routing behavior is changed.

Validation: source-level patch and ZIP integrity checks only. Rust compilation/tests were not run in this environment because Cargo/rustc availability is not assumed.

### 0.7.157 — Patch notes — 0.7.157 line-generation rollback (patch note)

- Replaced GE06/general line extraction and fitted line generation with the 0.7.139 implementation.
- Restored the 0.7.139 DSF line endpoint merger.
- Kept 0.7.156 bounded image read/decode and convert helpers in `objects.rs`; retained all later texture, GUI, material, pipeline and object features outside the line engine.

### 0.7.157 — MSFS2XP 0.7.157 — 0.7.139 line-generation rollback (release note)

This release restores the line-generation implementation from 0.7.139 without reverting the later texture and object pipeline.

#### Line generation restored

- The complete 0.7.139 `src/objects.rs` line-recognition and fitting logic is restored, including GE06 32-span cubic Bezier fitting and its bounded-error measured-polyline fallback.
- The 0.7.139 `src/xplane/dsf.rs` line endpoint-joining policy is restored.
- The temporary 0.7.155 rule that disabled Bezier controls for all GE06 custom lines is removed. GE06 lines should again be exported as fitted Bezier LINs where the 0.7.139 fitter succeeds, instead of long chains of sampled vertices.

#### Features retained

The later 0.7.156 non-line source is retained, including the GUI selectable/copyable logs, pavement and object handling, KTX2/GLTX signature recognition and quarantine, per-image timeouts, bounded texture reads/decodes, queued image workers, worker safety cap, texture planning safeguards, and compile hotfixes. The `objects.rs` image-processing paths that were added for KTX2 protection are selectively retained while its line-generation logic is restored.

#### Validation status

The line source was taken from the saved 0.7.139 archive. The selected KTX2 timeout/quarantine changes were reapplied to its texture-handling paths; the other current source modules were retained. ZIP integrity and source-level comparisons were checked. Rust compilation and tests were not run because Cargo/rustc are unavailable in this environment.

### 0.7.158 — Patch notes — 0.7.158 curves-only rollback to 0.7.135 (patch note)

- Restored the 12-span cubic Bezier fitter for ordinary and GE06 curves.
- Removed the GE06-specific 32-span override and RDP polyline fallback. A path that cannot be fitted within the normal curve budget remains as OBJ artwork.
- Preserved the GE06 final standalone-path cutoff and the later non-curve safeguards.

### 0.7.158 — MSFS2XP 0.7.158 — curves-only 0.7.135 rollback (release note)

Restores the 12-span cubic Bezier fitter and removes the 32-span GE06 override and RDP polyline fallback. A curve that cannot be represented within the normal fitter budget is retained as OBJ artwork. The 0.7.157 non-curve pipeline and the 0.40 m standalone GE06 LIN-path cutoff remain.

Rust build/tests were not run in the packaging environment because Cargo/rustc are unavailable.

### 0.7.159 — Patch notes — 0.7.159 curves-only rollback to 0.7.133 (patch note)

- Replaced the active GE06 line-atlas classifier with the 0.7.133 implementation. Later promotions for smooth short curves, position-connected UV-split curves and provisional curve fragments are no longer active.
- Kept the exact 0.7.133 twelve-span cubic fitter. No RDP/polyline fallback is allowed for curves.
- Made curve conversion fail closed: a failed Bezier or required atlas asset leaves the source component unconsumed for the residual OBJ writer.
- Annular rings and double-line pairs no longer receive emergency polyline/synthetic texture LINs when the curve path or source atlas cannot be converted.
- Non-curve texture, GUI, pavement, object and material code remains untouched.

### 0.7.159 — MSFS2XP 0.7.159 — 0.7.133 curve rollback with OBJ diagnostics (release note)

#### Curve recognition and fitting

- Restore the GE06 curve classifier from 0.7.133. The later open-smooth-curve promotion, multi-UV position-connected curve recovery and provisional short-fragment joining are removed from the active classifier.
- Restore the 0.7.133 twelve-span error-driven cubic Bezier fitter. Curves that exceed its fit budget are not approximated by a polyline LIN.

#### Failed conversions remain inspectable

- Failed annular Bezier fits, paired-double-line fits and ordinary line fits remain unconsumed, so their original mesh triangles flow to the residual OBJ artwork.
- Paired-double-line conversion now validates the Bezier path before writing its output assets. It also requires both real atlas crops and a valid combined texture; it no longer substitutes a synthetic stripe texture.
- Annular conversion no longer uses a cyclic polyline LIN or emergency texture LIN when Bezier/atlas conversion fails.
- A single-line texture/crop or LIN write failure also leaves the original triangles available to the OBJ path.

All non-curve modules remain based on the 0.7.157 safeguards, including bounded KTX2/GLTX image processing and GUI log improvements.

Validation is source-level plus ZIP/patch integrity. Cargo/rustc are unavailable in this environment, so Rust compilation and tests were not run.

### 0.7.160 — Patch notes — 0.7.160 cargo-apron curve OBJ diagnostic (patch note)

- Use airport `Parking.name`, `Parking.pos` and `Parking.radius_m` sourced from the BGL to derive the D3xx/L4xx cargo-apron bounds.
- Detect curved components only among GE06 line candidates intersecting those bounds.
- Leave selected triangles unconsumed, allowing the existing residual object writer to preserve the original texture/UV mapping in OBJ files.
- Keep straight lines in the target apron eligible for LIN output.
- Keep paired double-line rails together when either rail is selected.
- All GE06 curve classification/fitting and non-cargo-area line handling remain on the 0.7.159 / 0.7.133 rollback path.

### 0.7.160 — MSFS2XP 0.7.160 — D3xx/L4xx cargo-apron curve OBJ diagnostics (release note)

This diagnostic build changes only the VHHH GE06 curve routing decision inside the cargo apron.

#### BGL-derived area

The airport BGL contains D3xx stands D301–D319 and D321–D328, and L4xx stands L411–L417, L421–L427 and L431–L435. The diagnostic area is constructed at conversion time from the positions/radii of those actual parking records, rather than hardcoded airport coordinates. The bounds are expanded by the largest matching stand radius plus 24 m.

#### OBJ routing

Curved GE06 line candidates intersecting the BGL-derived area are deliberately withheld from the LIN writer. Their triangles are not marked as consumed, so the existing GE06 residual pipeline exports their original mesh artwork as textured OBJ objects. Straight line candidates inside the same area remain eligible for LIN conversion. If one side of a curve is recognised as part of a paired double line, both rails are routed to OBJ.

The normal routing outside D3xx/L4xx is unchanged. This is a diagnostic override, not a permanent line-classification change.

#### Validation

The BGL parking records were read from `ZH-521/Test/VHHH.bgl` (1,306,705 bytes). Source-level checks and ZIP integrity were performed. Cargo/rustc are unavailable in this environment, so Rust compilation and automated tests were not run.

### 0.7.161 — Patch notes — 0.7.161 cargo-apron fragment OBJ fix (patch note)

The 0.7.160 diagnostic only moved a component to OBJ when that individual component passed the curvature threshold. A physical curve can be split into several source/UV components; a short terminal fragment can look straight on its own and therefore remain a `.lin`.

The diagnostic now routes **every GE06 line candidate whose source vertices intersect the BGL-derived D3xx/L4xx cargo-apron envelope** to the existing residual OBJ path. This includes short, straight-looking fragments and both rails of paired double-line markings. Components outside the cargo zone keep their existing LIN behaviour.

The BGL-derived bounds and target stand selection are unchanged. The new regression test models a short straight-looking 1.8 m fragment beside D306 and an otherwise similar fragment outside the apron; only the in-zone fragment is diverted to OBJ.

Validation: source inspection and archive/patch checks. Rust compilation and tests were not run because Cargo/rustc are unavailable in this runtime.

### 0.7.161 — MSFS2XP 0.7.161 (release note)

This release closes a diagnostic gap in the VHHH D3xx/L4xx cargo apron. All GE06 line candidates within the BGL-derived cargo-apron bounds are preserved as original textured OBJ geometry, including short or locally straight-looking fragments that belong to a larger curve. Paired double-line rails follow the same OBJ route. GE06 line candidates outside this target apron remain eligible for the existing `.lin` conversion.

A regression test covers a short straight-looking fragment beside BGL stand D306 and verifies that a similar line outside the cargo apron remains on the LIN path.

Rust build/tests were not run because Cargo and rustc are unavailable in the packaging runtime.

### 0.7.162 — Patch notes — 0.7.162 ground-line restore (patch note)

This patch undoes the cargo-apron-specific diagnostic diversion introduced in 0.7.161. It does not globally classify geometry as linework: components must still pass the existing GE06 classifier and the normal centreline, Bezier and texture-crop checks. Components that fail those checks remain textured OBJ artwork.

The source vertex Y coordinate is intentionally ignored by ground-line geometry analysis. Line centreline points are calculated from X/Z, transformed to geographic longitude/latitude, and written as draped DSF lines.

### 0.7.162 — MSFS2XP 0.7.162 (release note)

#### Cargo-apron line restoration and ground-height handling

Version 0.7.161 deliberately routed every GE06 line candidate within the BGL-derived D3xx/L4xx cargo-apron zone to OBJ for diagnosis. That rule also captured valid curved and straight line fragments. Version 0.7.162 removes that diagnostic override. Cargo-apron candidates now continue through the ordinary GE06 LIN pipeline, including centreline recovery, Bezier fitting and atlas texture cropping.

Ground-line geometry is treated as 2D: the converter uses source X/Z and ignores source Y. Exported line anchors are converted to longitude/latitude and emitted as draped DSF line features, allowing X-Plane to follow the ground rather than preserving the source OBJ elevation.

The established artwork exclusions remain in place: runway digits and arrows, gate identifiers, aircraft stop-position markings, blended/translucent material artwork and uncertain glyph/stencil geometry remain OBJ artwork.

#### Validation

- Updated package version and release notes.
- Removed the cargo-apron-only OBJ override and its diagnostic-only test fixtures.
- Added a regression test that applies large, varying Y offsets to an otherwise unchanged GE06 ribbon and asserts an identical X/Z centreline and continued LIN eligibility.
- ZIP integrity and patch application checks are performed separately. Rust compilation and Cargo tests were not run because `cargo`/`rustc` are unavailable in this environment.

### 0.7.163 — Patch notes — 0.7.163 GE06 duplicate-topology ground-line fix (patch note)

- Remove the false line-extraction veto for ordinary GE06 ribbons with duplicate/overlapping face skins. Weld analysis vertices at 2 mm on X/Z only; preserve original OBJ mesh and UV records.
- Recover open-ribbon centrelines from opposite vertex pairs across the ribbon, ordered along the dominant atlas UV axis. This handles the near-coincident/T-junction topology in the supplied OBJ without measuring or filtering by source elevation.
- Pair remaining degree-four boundary junctions by their straightest continuation and use the normalized topology for area, perimeter and loop-count measurements.
- Ground-line anchors use X/Z only and continue to export as draped DSF line features. The 0.7.161 D3xx/L4xx cargo-apron diagnostic OBJ override remains disabled.
- Retain the OBJ treatment for arrows, runway numerals, gate identifiers, aircraft stop-position markings, blended artwork and ambiguous glyphs.
- Add a regression built from the supplied 74-vertex/92-triangle OBJ itself. It checks all 26 recovered UV-paired stations, approximately 0.20 m width, full-path Bezier eligibility and LIN classification, then repeats the checks with a 0.1 mm duplicate skin and large varying Y values.

Validation: numerical inspection of the supplied 74-vertex/92-triangle OBJ geometry, exact-OBJ regression fixture, archive integrity and clean patch-application checks. Rust build/tests were not run: Cargo/rustc are unavailable in the environment.

### 0.7.163 — MSFS2XP 0.7.163 (release note)

#### GE06 duplicate-topology and curved ground-line recovery

The supplied GE_LINE OBJ is a narrow curved ribbon, not elevated object artwork: its vertices all have the same source Y value, while its X/Z coordinates and UVs describe the ground marking. The failure was caused by topology, not elevation. The ribbon contains duplicate/overlapping triangle faces and vertex copies that differ by fractions of a millimetre. Those copies created non-manifold boundary junctions; the old strict boundary logic could reject the component or produce mismatched side chains, leaving the marking as an OBJ.

Version 0.7.163 removes that false topology inhibitor. Ground-marking analysis now welds positions within 2 mm on X/Z only, removes duplicate planar faces from area/perimeter measurements, and resolves degree-four boundary junctions. For open ribbons with a clear atlas direction, it pairs the two vertices across each narrow cross-section and orders those midpoints along the dominant UV axis. That produces a continuous centreline through the curve without relying on the duplicated triangle boundary. UVs and source triangles remain untouched for atlas cropping and OBJ fallback.

Source Y is ignored throughout ground-line analysis. Recovered line anchors are mapped to geographic longitude/latitude and emitted as draped DSF line features, so X-Plane conforms them to the underlying ground. The 0.7.161 D3xx/L4xx cargo-apron diagnostic OBJ override remains disabled. Runway numerals, arrows, gate identifiers, aircraft stop-position markings, blended artwork and ambiguous glyphs retain their OBJ safeguards; components that still fail Bezier fitting or source-atlas cropping also remain OBJ.

#### Regression coverage

The curved duplicate-skin regression now offsets the duplicate vertices by 0.1 mm in X/Z while assigning large, varying source Y values. It checks that the welded planar topology yields one boundary loop, the recovered width remains approximately 0.2 m, the centreline follows the curve, Bezier fitting succeeds and the component remains eligible for custom LIN export.

#### Validation status

The supplied 74-vertex/92-triangle OBJ geometry was numerically inspected: it contains repeated and near-coincident geometry, and its UV cross-sections provide 26 paired midpoint stations with an approximately 0.20 m width. Archive integrity and clean patch application are checked. Rust compilation and Cargo tests were not run because `cargo` and `rustc` are unavailable in this environment. A fresh VHHH conversion and WED/X-Plane inspection remain necessary.

### 0.7.164 — Patch notes — 0.7.164 GE06 topology ownership compile hotfix (patch note)

The 0.7.163 `marking_open_boundary_midline` helper moved `topology.positions` before calling `marking_planar_boundary_cycles(&topology)`. Since the positions map is not `Copy`, that partially moved `topology` and caused Rust error E0382.

The call order is corrected: the boundary cycles are now computed first while `topology` is intact, and the positions map is moved afterward. The returned boundary cycles own their data, so the topology borrow ends before the field move.

This does not alter line classification or geometry processing. The 0.7.163 X/Z-only 2 mm welding, duplicate triangle normalization, UV-paired midpoint centreline extraction, source-Y-independent ground-line analysis, draped LIN export and OBJ safeguards are unchanged.

#### Validation

The source was checked to ensure the topology borrow precedes the field move and that the affected block occurs once. ZIP integrity and patch application are checked separately. Cargo build and tests could not be run because `cargo` and `rustc` are not installed in this environment.

### 0.7.164 — MSFS2XP 0.7.164 (release note)

#### GE06 topology ownership compile hotfix

Fixes the E0382 partial-move compiler error in `marking_open_boundary_midline`. The function now extracts the boundary cycles while the planar topology is still intact, then moves its positions map after the borrow ends.

No geometry or classification behavior changes from 0.7.163. The duplicate/non-manifold ribbon recovery, 2 mm X/Z analysis weld, UV-paired centreline, source-Y-independent ground-line analysis, draped custom LIN output, cargo-apron LIN restoration and OBJ safeguards are preserved.

#### Validation status

Source-order verification and archive/patch integrity checks were performed. Rust compilation and Cargo tests were not run because the Rust toolchain is unavailable in this environment. A fresh VHHH conversion and WED/X-Plane inspection remain necessary.

### 0.7.165 — Patch notes — 0.7.165 GE06 topology borrow compile fix (patch note)

The reported E0382 error still showed the compiler seeing `let positions = topology.positions;` before `marking_planar_boundary_cycles(&topology)`. Although 0.7.164 reordered those statements, the field move is unnecessary and makes correctness depend on that ordering.

Replace the field move with `let positions = &topology.positions;`. The boundary extractor and all later lookups now use shared references. This means the complete `topology` remains intact throughout the helper, no `HashMap` clone is made, and the original partial-move pattern cannot recur even if the boundary call is moved below the positions binding.

This is an ownership-only compile fix. It does not change geometry, the 2 mm X/Z analysis weld, duplicate-face normalization, UV-paired centreline extraction, source-Y-independent line analysis, draped LIN output, or OBJ safeguards.

#### Validation

The source was inspected to confirm that `topology.positions` is borrowed rather than moved, and that the boundary call still borrows the complete `topology`. Patch whitespace/application and ZIP integrity checks were performed. Rust compilation and Cargo tests could not be run because `cargo` and `rustc` are unavailable in this environment.

### 0.7.165 — MSFS2XP 0.7.165 (release note)

#### GE06 topology borrow compile fix

Fixes the repeated Rust E0382 partial-move failure in `marking_open_boundary_midline`. The helper now keeps `positions` as a shared reference to `topology.positions` rather than moving the `HashMap` out of `topology`. The boundary-cycle helper can therefore borrow the complete topology regardless of statement ordering. This avoids both a partial move and an unnecessary clone.

No line geometry, elevation handling, topology welding, UV pairing, LIN/OBJ classification or export behavior is changed. All 0.7.163 GE06 duplicate-topology and ground-draping behavior, plus the 0.7.164 ownership correction, remain intact.

#### Validation status

The affected source block was checked for absence of a field move, and patch whitespace/application and ZIP integrity checks were performed. Rust compilation and Cargo tests were not run because `cargo` and `rustc` are unavailable in this environment. A fresh VHHH conversion and WED/X-Plane inspection remain necessary.

### 0.7.166 — 0.7.166 — GE06 radius-based duplicate welding and regression fixes (patch note)

#### What changed

- Replaced rounded-cell-only X/Z welding with a nearest-representative search across adjacent 2 mm cells. Points within 2 mm now weld even when they lie on opposite sides of a fixed-grid boundary.
- Used the same position welding for planar boundary topology and UV cross-section aggregation. Elevation remains irrelevant to line reconstruction.
- Counted unique source vertex IDs once when building UV stations and sorted station candidates deterministically before pairing.
- Updated the repeated-face regression to expect one valid boundary loop after the duplicate face is removed from analysis.

#### Why the reported tests failed

`ge06_duplicate_near_coincident_ribbon_recovers_ground_line` failed because two 0.1 mm-offset vertex pairs straddled 2 mm quantization boundaries. The old key function assigned different keys, leaving the duplicated skin non-manifold and returning zero boundary loops. Radius-based welding resolves those pairs independent of grid alignment.

`nonmanifold_skinny_atlas_ribbon_uses_strict_pca_uv_fallback` used a repeated triangle as its only source of non-manifold edge counts. The new duplicate-face normalization correctly removes that repeated face, so the resulting quad has one clean boundary loop. The regression was renamed and its expected loop count updated; it still verifies that the narrow, UV-elongated feature is eligible for `.lin` classification.

#### Preserved behavior

- Only analysis geometry is welded. Exported source triangles, original positions and UV coordinates are not modified.
- Source Y is ignored for ground-line recognition and recovered paths remain terrain-draped in X-Plane.
- Existing runway arrows/numbers, gate labels, stop-position objects and ambiguous glyph safeguards are unchanged.
- The 0.7.161 D3xx/L4xx diagnostic OBJ override remains disabled.

#### Validation status

The patch is checked for clean application and the source ZIP is checked for integrity. Rust compilation and Cargo tests were not run in this environment because `cargo` and `rustc` are unavailable. Please run the full Cargo test suite, especially the two updated regression cases, against this release.

### 0.7.166 — MSFS2XP 0.7.166 (release note)

This release fixes two GE06 topology regression failures reported after 0.7.165.

- Near-coincident X/Z points are now welded by actual distance (2 mm) rather than fixed-grid rounding. This fixes the edge-cell case where two points 0.1 mm apart were assigned different keys.
- UV-paired ribbon recovery uses the same weld and aggregates each source vertex once, then applies deterministic ordering before cross-section matching.
- Duplicate source faces are normalized during analysis. The repeated-face skinny-ribbon fixture therefore has one valid boundary loop instead of being forced through the strict PCA fallback.
- Source elevation remains ignored for line geometry; exported lines remain draped over the X-Plane ground. Original UV coordinates and source OBJ data are preserved.

The reported regression logic has been updated accordingly. Cargo compilation and tests were not run while preparing this package because the Rust toolchain is unavailable in this environment; a full test run is still required.

## 0.7.169 — Line path ordering, vertex reduction and selectable-log scrolling

### Corrected line reconstruction

- Prefer the connected ribbon boundary chains over UV sorting when a single valid boundary loop exists. UV charts can be mirrored, repeated or locally discontinuous; sorting stations alone could connect unrelated sides of a zig-zag and create diagonal shortcuts.
- Validate recovered centreline paths against local step continuity and the measured ribbon length and width. Reject implausible UV pairings rather than exporting a visibly incorrect line.
- Retain UV-paired recovery as a fallback for open ribbons with T-junctions or duplicate edges. For non-manifold ribbons, do not fall back to ambiguous PCA branch stitching when no coherent UV path exists; retain the source OBJ rather than inventing a connection.
- Add a sharp zig-zag regression fixture checking the recovered route length, measured width, preservation of corners and Bezier fit.

### Fewer unnecessary vertices

- Apply bounded Ramer–Douglas–Peucker simplification to closed rings as well as open paths. Closed loops are split into two arcs for simplification and rejoined at the original seam.
- Increase the simplification tolerance modestly for dense triangulation samples while retaining geometric error bounds.
- Detect and protect significant corners before smoothing and Bezier fitting, so genuine bends are retained while small triangulation ripples are removed.
- Add a closed-ring regression test for vertex reduction, seam closure and maximum geometric deviation.

### macOS log selection and scrolling

- Put the full-height selectable log document inside an outer vertical scroll area. This avoids relying on the multiline editor's own clipped viewport, which prevented selection dragging from scrolling on some macOS input backends.
- While the log editor has focus and the primary pointer is held, scroll the outer viewport when the pointer is dragged near or beyond its top or bottom edge. Request repaint during the drag so scrolling continues smoothly.
- Keep text selection and ⌘C, plus the Copy all log control.

### Validation status

Source changes, version metadata, cumulative changelog and patch whitespace/application are checked; the source ZIP integrity is checked. Cargo compilation and tests were not run because `cargo` and `rustc` are unavailable in this environment. The new closed-loop and sharp-zig-zag tests must be run with the Rust toolchain, followed by a fresh scenery conversion and macOS log-selection check.


## 0.7.186 — VHHH mixed road/pavement routing, dead-end tangent correction, bulk KTX2 conversion

- Tightened open Bezier endpoint handles to the first non-degenerate ordered source segment at each end. The endpoint tangent no longer averages later samples that can be skewed by nearby crossing/return branches, addressing the remaining dead-end curl including the reported VHHH location.
- Added per-mesh road-surface extraction for mixed projected asphalt assets. Explicit road meshes are emitted as draped OBJ geometry before the remaining pavement is classified for `.pol`; this allows VHHH_ASP_B assets to contain both road objects and pavement polygons.
- Added `ktx2-batch-to-png` CLI command and bulk conversion UI: multi-select KTX2 files in Finder, choose an output folder, convert all selected files, and continue after individual file errors with a final success/failure summary.
