-keep class dev.dioxus.main.MainActivity {
  public <init>(...);
  java.lang.String filesDirPath();
  java.lang.String defaultSystemProxy();
  void openExternalUrl(java.lang.String);
  void shareFile(java.lang.String, java.lang.String);
  void setFullscreenMode(boolean);
  void enterPipMode();
  void updatePlaybackService(boolean, boolean, boolean, boolean, java.lang.String, java.lang.String, java.lang.String, long, long, float);
  void openGoogleLogin();
  void pickMediaFile(java.lang.String);
  void installApk(java.lang.String);
  native <methods>;
}

-keep class dev.dioxus.main.MediaPlaybackService {
  public <init>(...);
}
