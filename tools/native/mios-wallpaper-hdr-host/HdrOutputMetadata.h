#pragma once
#include <QString>
struct HdrOutputMetadata {
    bool valid=false;
    double referenceNits=0;
    double peakNits=0;
    double minimumNits=0;
    bool extendedLinear=false;
};
// Read-only independent Wayland connection. Unknown, changed, failed or
// incomplete color metadata must return invalid (never infer HDR from EDID alone).
HdrOutputMetadata queryHdrOutput(const QString &screenName);
