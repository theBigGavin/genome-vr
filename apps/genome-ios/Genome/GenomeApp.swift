import SwiftUI

@main
struct GenomeApp: App {
    @State private var model: AppModel

    init() {
        _model = State(initialValue: AppModel(visitor: GoFrpVisitor()))
    }

    var body: some Scene {
        WindowGroup {
            ContentView(model: model)
        }
    }
}
