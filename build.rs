fn main() {
    println!("cargo:rerun-if-changed=assets/lernzeit.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/lernzeit.ico")
            .set("ProductName", "Lernzeit")
            .set("FileDescription", "Lernzeit")
            .set("OriginalFilename", "Lernzeit.exe")
            // Windows requires a compatibility declaration for layered child windows;
            // Common Controls 6 provides the installer's task dialog.
            .set_manifest(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
    <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
        <application>
            <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
        </application>
    </compatibility>
    <dependency>
        <dependentAssembly>
            <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
        </dependentAssembly>
    </dependency>
</assembly>"#)
            .compile()
            .expect("Could not compile the Windows icon and version information");
    }
}
