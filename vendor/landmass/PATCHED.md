# landmass 0.9.3, patched

Copied from crates.io (`landmass` 0.9.3, MIT OR Apache-2.0, https://github.com/andriyDev/landmass).

One change, in `src/query.rs` `find_path`: the loop that turns the A* corridor into corner points
(`find_next_point_in_straight_path`, a funnel) has no bound. With degenerate portals (zero width,
or wound the wrong way, as tile stitching can produce) the funnel alternates between one portal's
two endpoints without advancing, and the loop grows the corner list until the process runs out of
memory: one query in Ishalgen (`220010000`, from 1560.0, 858.9, 250.5 to 1542.2, 745.3, 248.2)
tried to allocate 4 GB. The patch returns `NoPathFound` when a step neither advances along the
corridor nor moves, when a corridor position repeats 64 times, or after 2048 corners.

Second change, in `src/query.rs`: `SampledPoint::polygon_index()`, the polygon of the island's
navigation mesh a sampled point is on (landmass keeps the polygon order of the mesh it was given),
so aion-nav can look up per-polygon data it stores beside the mesh (the ceiling over each polygon).
