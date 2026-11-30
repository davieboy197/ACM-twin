# memory/chroma_db.py
import os
import time
from chromadb import PersistentClient
from ollama import embed

client = PersistentClient(path="user_data/chroma")
collection = client.get_or_create_collection("memories")

def add_memory(text, tags):
    emb = embed(model="nomic-embed-text", input=text)['embedding']
    collection.add(
        ids=[f"mem_{int(time.time())}"],
        embeddings=[emb],
        documents=[text],
        metadatas=[{"tags": tags, "timestamp": time.time()}]
    )

def retrieve_memories(query, n=3):
    emb = embed(model="nomic-embed-text", input=query)['embedding']
    results = collection.query(query_embeddings=[emb], n_results=n)
    return results['documents'][0] if results['documents'][0] else []
