import 'package:flutter/material.dart';

// ==========================================
// WILLCRAFT GLOBAL - ALL-IN-ONE STARTER KIT
// ==========================================

void main() {
  runApp(const WillCraftApp());
}

class WillCraftApp extends StatelessWidget {
  const WillCraftApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'WillCraft Global',
      theme: ThemeData(
        primarySwatch: Colors.indigo,
        fontFamily: 'Poppins', // Ensure you have this font or remove this line
        useMaterial3: true,
      ),
      home: const HomePage(),
      routes: {
        '/builder': (context) => const BuilderScreen(),
        '/ai': (context) => const AIHelperScreen(),
        '/service-legacy': (context) => const ServiceLegacyScreen(),
      },
    );
  }
}

// ==========================================
// DATA MODELS
// ==========================================

class Section {
  final String title;
  final String description;
  bool isSelected;

  Section({
    required this.title,
    required this.description,
    this.isSelected = false,
  });
}

class LawFirmClient {
  final String firmName;
  final String firmId;
  final bool hasAccessToAI;

  LawFirmClient({
    required this.firmName,
    required this.firmId,
    this.hasAccessToAI = true,
  });
}

// ==========================================
// AI ASSISTANT LOGIC
// ==========================================

class AIAssistant {
  static const String UK = "UK";
  
  static Map<String, dynamic> responses = {
    "executor": {
      UK: "Executor must be over 18. An executor can also be a beneficiary — that restriction applies to witnesses, not executors.",
    },
    "guardian": {
      UK: "Must be over 18 and willing to take responsibility.",
    },
    "witness": {
      UK: "Two witnesses required who are not beneficiaries.",
    },
  };

  static String getResponse(String query) {
    query = query.toLowerCase();
    for (var entry in responses.entries) {
      if (query.contains(entry.key)) {
        return "🤖 $UK Response:\n${entry.value[UK]}";
      }
    }
    return "🧠 I'm still learning — would you like me to look up more info?";
  }
}

// ==========================================
// SCREENS & UI
// ==========================================

// --- HOME PAGE ---
class HomePage extends StatefulWidget {
  const HomePage({super.key});

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  late List<Section> sections;

  @override
  void initState() {
    super.initState();
    sections = [
      Section(title: "Personal Details", description: "Your basic information"),
      Section(title: "Executors & Trustees", description: "Who will carry out your will"),
      Section(title: "Beneficiaries", description: "Who gets your assets"),
      Section(title: "Funeral Wishes", description: "Your wishes after death"),
      Section(title: "Digital Assets", description: "Social media, crypto, online accounts"),
      Section(title: "Little Secret", description: "A message for someone special"),
      Section(title: "Service Legacy", description: "For armed forces, police, or fire services"),
    ];
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: const Text("WillCraft Global"),
        backgroundColor: Colors.indigo,
        foregroundColor: Colors.white,
      ),
      body: ListView.builder(
        padding: const EdgeInsets.all(16),
        itemCount: sections.length,
        itemBuilder: (context, index) {
          return Card(
            elevation: 2,
            margin: const EdgeInsets.only(bottom: 12),
            child: ListTile(
              leading: Icon(Icons.check_circle_outline, color: Colors.indigo),
              title: Text(sections[index].title, style: const TextStyle(fontWeight: FontWeight.bold)),
              subtitle: Text(sections[index].description),
              trailing: const Icon(Icons.arrow_forward_ios, size: 16),
              onTap: () {
                Navigator.pushNamed(context, '/builder');
              },
            ),
          );
        },
      ),
      floatingActionButton: FloatingActionButton.extended(
        onPressed: () => Navigator.pushNamed(context, '/ai'),
        label: const Text("Ask AI Assistant"),
        icon: const Icon(Icons.smart_toy),
        backgroundColor: Colors.amber,
      ),
    );
  }
}

// --- BUILDER SCREEN ---
class BuilderScreen extends StatelessWidget {
  const BuilderScreen({super.key});

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text("Build Your Will")),
      body: Padding(
        padding: const EdgeInsets.all(24.0),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text("Let's craft your legacy...", style: TextStyle(fontSize: 24, fontWeight: FontWeight.bold)),
            const SizedBox(height: 16),
            const Text("This section is where users will input their personal details, executors, and wishes. The full form logic connects here."),
            const Spacer(),
            SizedBox(
              width: double.infinity,
              child: ElevatedButton.icon(
                onPressed: () => Navigator.pop(context),
                icon: const Icon(Icons.arrow_back),
                label: const Text("Back to Home"),
                style: ElevatedButton.styleFrom(padding: const EdgeInsets.symmetric(vertical: 16)),
              ),
            )
          ],
        ),
      ),
    );
  }
}

// --- AI HELPER SCREEN ---
class AIHelperScreen extends StatefulWidget {
  const AIHelperScreen({super.key});

  @override
  State<AIHelperScreen> createState() => _AIHelperScreenState();
}

class _AIHelperScreenState extends State<AIHelperScreen> {
  final TextEditingController _controller = TextEditingController();
  String? _lastResponse;

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text("AI Assistant – Legal Assistant")),
      body: Padding(
        padding: const EdgeInsets.all(24.0),
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            const Icon(Icons.psychology_alt, size: 64, color: Colors.indigo),
            const SizedBox(height: 24),
            const Text("Ask AI Assistant anything about your will:", textAlign: TextAlign.center),
            const SizedBox(height: 16),
            TextField(
              controller: _controller,
              decoration: InputDecoration(
                hintText: "e.g., Who can be my executor?",
                border: OutlineInputBorder(borderRadius: BorderRadius.circular(12)),
                suffixIcon: IconButton(
                  icon: const Icon(Icons.send),
                  onPressed: () {
                    setState(() {
                      _lastResponse = AIAssistant.getResponse(_controller.text);
                    });
                  },
                ),
              ),
              onSubmitted: (val) {
                setState(() {
                  _lastResponse = AIAssistant.getResponse(val);
                });
              },
            ),
            if (_lastResponse != null) ...[
              const SizedBox(height: 24),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.all(16),
                decoration: BoxDecoration(
                  color: Colors.indigo.shade50,
                  borderRadius: BorderRadius.circular(12),
                  border: Border.all(color: Colors.indigo.shade200),
                ),
                child: Text(_lastResponse!, style: const TextStyle(fontSize: 16)),
              ),
            ]
          ],
        ),
      ),
    );
  }
}

// --- SERVICE LEGACY SCREEN ---
class ServiceLegacyScreen extends StatelessWidget {
  const ServiceLegacyScreen({super.key});

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text("Your Service Legacy")),
      body: Center(
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            const Icon(Icons.military_tech, size: 64, color: Colors.amber),
            const SizedBox(height: 16),
            const Text("Coming Soon", style: TextStyle(fontSize: 24, fontWeight: FontWeight.bold)),
            const Padding(
              padding: EdgeInsets.all(24.0),
              child: Text("Special privileged wills and legacy planning for military, police, and emergency services."),
            ),
          ],
        ),
      ),
    );
  }
}
