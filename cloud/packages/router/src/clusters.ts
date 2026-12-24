// Question clusters, the `k` of citation history (RFC 0001 §10.3): online k-means over one
// org's question embeddings, at most `MAX_CLUSTERS`. Only the question's embedding is used:
// it is the asker's own text, and nothing of a node's content is embedded off the device.

import { cosine } from "./route.ts";

export const MAX_CLUSTERS = 64;
/** A question at least this close joins a cluster while there is still room for new ones. */
const JOIN = 0.8;

export interface Cluster {
  readonly centroid: readonly number[];
  readonly size: number;
}

function nearest(clusters: readonly Cluster[], question: readonly number[]): { index: number; similarity: number } {
  let index = -1, similarity = -Infinity;
  clusters.forEach((cluster, i) => {
    const s = cosine(cluster.centroid, question);
    if (s > similarity) {
      index = i;
      similarity = s;
    }
  });
  return { index, similarity };
}

/** The cluster `question` belongs to (the index of it), and the clusters with it counted. */
export function assign(clusters: readonly Cluster[], question: readonly number[]): { cluster: number; clusters: Cluster[] } {
  const found = nearest(clusters, question);
  if (found.index < 0 || (found.similarity < JOIN && clusters.length < MAX_CLUSTERS)) {
    return { cluster: clusters.length, clusters: [...clusters, { centroid: question, size: 1 }] };
  }
  const next = [...clusters];
  const { centroid, size } = clusters[found.index] as Cluster;
  next[found.index] = { centroid: centroid.map((v, i) => v + ((question[i] ?? 0) - v) / (size + 1)), size: size + 1 };
  return { cluster: found.index, clusters: next };
}
