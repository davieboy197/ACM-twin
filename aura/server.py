# server.py - Main AURA Server
import os
import json
import time
from datetime import datetime
from flask import Flask, request, jsonify
from flask_cors import CORS
from core.digital_dna import DigitalDNA
from core.context_engine import suggest_action
from memory.chroma_db import add_memory, retrieve_memories

app = Flask(__name__)
CORS(app)

dna = DigitalDNA()
HEARTBEAT_FILE = "user_data/last_heartbeat.txt"

@app.route('/context', methods=['POST'])
def receive_context():
    data = request.json
    dna.update_from_context(data)
    
    with open(HEARTBEAT_FILE, 'w') as f:
        f.write(str(time.time()))
    
    suggestion = suggest_action(data, dna.dna)
    return jsonify({"suggestion": suggestion})

@app.route('/memory', methods=['POST'])
def add_user_memory():
    text = request.json.get("text")
    tags = request.json.get("tags", [])
    add_memory(text, tags)
    return jsonify({"status": "added"})

@app.route('/chat', methods=['POST'])
def chat():
    query = request.json.get("query")
    memories = retrieve_memories(query)
    context = "\n".join(memories) if memories else ""
    
    prompt = f"""
You are {dna.dna['name']}'s AURA twin.
Context from your life:
{context}
User: {query}
AURA:
    """
    from ollama import chat
    response = chat(model='llama3:8b-instruct-q4_K_M', messages=[{'role': 'user', 'content': prompt}])
    return jsonify({"reply": response['message']['content']})

@app.route('/config', methods=['GET', 'POST'])
def config():
    if request.method == 'POST':
        with open("aura_config.json", 'w') as f:
            json.dump(request.json, f)
        return jsonify({"status": "saved"})
    else:
        return jsonify(json.load(open("aura_config.json")))

@app.route('/heartbeat')
def heartbeat():
    if os.path.exists(HEARTBEAT_FILE):
        with open(HEARTBEAT_FILE) as f:
            last = float(f.read())
        alive = (time.time() - last) < 300
        return jsonify({"alive": alive})
    return jsonify({"alive": False})

if __name__ == '__main__':
    app.run(host='0.0.0.0', port=3000)
