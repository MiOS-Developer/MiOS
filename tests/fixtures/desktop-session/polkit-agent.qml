// AI-hint: Fixture: stand-in polkit agent with two identities, put into PolkitPrompt.qml by the session tests.
QtObject {
        id: agent
        property bool isActive: true
        property QtObject flow: QtObject {
            property var identities: [{id: 4242, string: "wheel", isGroup: true}, {id: 1, string: "other", isGroup: false},
                                      {id: 4242, string: "renamed", isGroup: false}]
            property var selectedIdentity: identities[1]
            signal authenticationFailed()
            onSelectedIdentityChanged: { failed = true; authenticationFailed() }  // what Quickshell does: the first session ends
            property string message: "Install software"
            property string supplementaryMessage: ""
            property bool responseVisible: false
            property bool failed: false
            function submit(secret) {
                console.warn("ANSWER", selectedIdentity.string, secret)
                if (secret === "wrong") authenticationFailed()
            }
            function cancelAuthenticationRequest() { console.warn("CANCELLED") }
        }
    }
