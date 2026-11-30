#!/bin/bash
set -e

echo "🚀 Installing AURA – Your Autonomous Digital Twin"
echo "🔒 All data stays on your machine. No internet required after setup."

# Create project dir
mkdir -p ~/aura
cd ~/aura

# Install Ollama (local LLM)
if ! command -v ollama &> /dev/null; then
  echo "⬇️ Installing Ollama..."
  curl -fsSL https://ollama.com/install.sh | sh
fi

# Pull models
echo "🧠 Pulling AI models..."
ollama pull llama3:8b-instruct-q4_K_M
ollama pull nomic-embed-text

# Set up Python
python3 -m venv venv
source venv/bin/activate

# Install deps
pip install flask flask-cors flask-socketio websockets ollama chromadb sentence-transformers torch transformers

# Create user data dir
mkdir -p user_data

# Set local DNS alias
echo "127.0.0.1 aura.local" | sudo tee -a /etc/hosts > /dev/null

echo "✅ Installation complete!"
echo "👉 Run: cd ~/aura && source venv/bin/activate && python server.py"
echo "🌐 Open http://aura.local:3000 in your browser"
