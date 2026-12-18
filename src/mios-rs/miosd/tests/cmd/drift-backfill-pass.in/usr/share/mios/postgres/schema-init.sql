CREATE TABLE IF NOT EXISTS agent_memory (
    id bigint PRIMARY KEY,
    emb vector(768)
);
