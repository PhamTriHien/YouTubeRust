-keep class dev.dioxus.main.MainActivity {
  public <init>(...);
  java.lang.String filesDirPath();
  void openExternalUrl(java.lang.String);
  void shareFile(java.lang.String, java.lang.String);
  void setFullscreenMode(boolean);
  void enterPipMode();
  void updatePlaybackService(boolean, boolean, java.lang.String, java.lang.String, java.lang.String, long, long);
  void openGoogleLogin();
  native <methods>;
}

-keep class dev.dioxus.main.MediaPlaybackService {
  public <init>(...);
}
