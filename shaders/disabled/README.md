# Disabled shader source copies

The original hand-written mesh shader sources are retained here as references. Corrected copies are
now staged in `../replace/` for build-time compilation and runtime replacement:

- `adc5c689b0552cc2` rigid prop foliage and `89a622617919c92a` skinned prop foliage
  (both include `foliage_mesh_common.hlsli`)
- `a6a6702e5c2a8ba9` ground cover
- `b7a81f5b96f4ca93` standard deferred-PBR meshlet shader

## Packed foliage meshlet correction

The foliage and ground-cover sources were previously disabled after vertex explosions on palms, plants and
ground cover (issue #16). The packed-group bug was that vertex and primitive lanes use independent packed
strides, but the shader selected one meshlet descriptor for both. It could therefore read a primitive list
from a different meshlet than the vertices it indexed.

The active copies now:
- select vertex-side and primitive-side meshlet descriptors independently;
- use the packed vertex and primitive strides for output counts and per-lane offsets;
- offset each primitive group's local indices by that group's packed vertex stride; and
- emit degenerate padding for lanes beyond a meshlet's actual vertex or primitive counts.

The rigid foliage path also resolves the primitive-side indirect meshlet entry independently.

These source changes still require a DXC build and in-game comparison against the translated shaders at the
gas station scene with plants (`LARP_SHADER_SAVE`) before their visual correctness or performance can be
considered verified. The PBR mesh shader was removed in the same historical test, but was not identified as
the cause of issue #16; it is restored separately as a lower-impact experiment.
