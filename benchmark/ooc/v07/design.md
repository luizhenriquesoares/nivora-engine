# Nivora 0.7 — spatial partition scheduling

## Evidence and decision

- [Aggarwal & Vitter (1988)](https://research.ibm.com/publications/the-inputoutput-complexity-of-sorting-and-related-problems) model transfers in blocks. Count source blocks decoded as well as bytes written. One sparse selection can cost a complete block.
- [Schütz et al. (2020)](https://onlinelibrary.wiley.com/doi/10.1111/cgf.14134) partition by hierarchical counting sort, then index chunks locally. The [PotreeConverter chunker](https://github.com/potree/PotreeConverter/blob/develop/Converter/src/chunker_countsort_laszip.cpp) uses a grid and a point threshold. A point-count cap alone gives different byte footprints for different Extra Bytes layouts.
- [PDAL COPC writer](https://github.com/PDAL/PDAL/blob/master/io/CopcWriter.cpp#L332-L390) receives a PointView, assigns references to cells and reprocesses large cells. A full input view is a poor fit for this particular memory target. This does not imply PDAL always exhausts RAM.
- [Untwine](https://github.com/hobuinc/untwine#staging-buffers) buffers by voxel before spilling. Increasing fanout and buffer sizes together can increase memory. Bound the total across siblings.
- [LASzip reader](https://github.com/LASzip/LASzip/blob/master/src/lasreadpoint.cpp) uses a chunk table to seek and restart decoding. Nivora schedules logical blocks of 100,000 records. They are not necessarily physical LAZ chunks or disk reads.

## Why this change

The previous compact tree wrote monotonically increasing, delta-coded source
ordinals per octant. Draining each child independently decoded the same
source blocks again whenever siblings overlapped in acquisition order.
A global Morton sort would introduce another permutation and require
additional storage. An unbounded decoded cache would undermine the RSS goal.

Version 0.7 keeps the existing grid sampler, stable child order and external
subdivision. After sealing each partition, take the longest contiguous
prefix of siblings whose actual combined point count times (record width
+ 8 bytes per ordinal) fits the subtree byte budget. At least two must fit.
Otherwise retain single-child streaming and recursive subdivision for
oversized partitions. No reordered nodes or merged spatial boundaries.

For each eligible group, merge by the smallest next source block across
up to eight lanes. Binary search each matching suffix for its end within
that block. Decode the sorted union in bounded batches. Scatter records
into independent packed lanes, then release ordinals before local indexing
and parallel compression. For block sets B_i, scheduled reads go from
sum |B_i| to |union B_i| within that group. Disjoint sets save zero.
The upper bound on the reduction factor is eight within one group.
Additional work is bounded by eight head checks per distinct block plus
range searches and one copy per record.

The 480 MiB maximum covers grouped payload and ordinals only. Decoder
batches, compression workers, node indices, metadata, allocator slack and
the hierarchy are separate. The RAM hint is not a hard cap. Extremely wide
records, deep skew and large hierarchies require independent tests.
This scheduler applies to compact mode only. Small packed conversions
and explicit full-record disk spill remain separate controls.
